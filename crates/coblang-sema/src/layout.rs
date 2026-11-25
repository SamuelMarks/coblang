//! Data Division level-hierarchy normalization, byte-exact layout, `REDEFINES`, `66 RENAMES`, `OCCURS`/`ODO`, and `VALUE` validation.

use std::collections::BTreeSet;

use coblang_common::{
    ByteOffset, DataItemId, Dialect, FileConnectorId, LevelNumber, Result, ScaleFactor, ScopeId,
    SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, OdoComplexity, RedefinesChainPolicy,
    RelaxedSyntaxMode, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, DataCategory, DynamicOdoPresence, HirCondition88,
    HirConstValue, HirDataItem, HirDecimalSign, HirExternalCaseMode, HirFigurative, HirOccursDim,
    HirSortDirection, HirStorageSection, HirTableKey, HirType, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    DataDivision, DataEntry, DataEntryName, ExternalLinkage, FigurativeValue, GlobalVisibility,
    KeyOrder, OccursClause, OccursUpperBound, ResidencyKind, SyncAlignment, UsageKind, ValueAtom,
    ValueClause,
};

use crate::picture::{ElementaryClauses, PictureContext, compile_elementary_type};
use crate::symbols::{Condition88List, ResolvedSymbol, SymbolCandidate, SymbolTable};

/// Strongly-typed dialect policy governing `SYNCHRONIZED` byte alignment boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncDialectRule {
    /// `SYNCHRONIZED` ignored (`synchronized-clause: ignore`, 1-byte alignment).
    Ignored,
    /// Micro Focus non-`IBMCOMP` mode (`ibm-sync: no` — 1-byte align on binary/float, 8-byte on pointers).
    MicroFocus,
    /// IBM / `GnuCOBOL` default / `IBMCOMP` mode (`1`/`2`/`4`-byte binary align, `8`-byte `COMP-2`/pointer align).
    IbmDefault,
    /// ISO COBOL 2002/2014/2023 natural power-of-two alignment (`1`/`2`/`4`/`8`-byte binary/float/pointer align).
    Cobol2002,
}

impl SyncDialectRule {
    /// Selects the [`SyncDialectRule`] from `dialect` configuration and feature dispositions.
    ///
    /// # Arguments
    ///
    /// * `dialect` - Active [`DialectConfig`].
    #[must_use]
    pub fn from_dialect_config(dialect: &DialectConfig) -> Self {
        if dialect.feature_rules.get("synchronized-clause")
            == Some(&coblang_diag::FeatureDisposition::Ignore)
        {
            return Self::Ignored;
        }
        let ibm_sync_rule = dialect.feature_rules.get("ibm-sync").copied();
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

    /// Computes natural byte alignment (`1`, `2`, `4`, or `8`) for `ty` under `sync` and `usage`.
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
                | HirType::ObjectRef { .. } => 8,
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
                    let sz = ty.static_byte_size();
                    if sz > 8 { 8 } else { sz }
                }
                HirType::National { .. } | HirType::NationalEdited { .. } => 2,
                _ => 1,
            },
            Self::Cobol2002 => match ty {
                HirType::BinaryInt { byte_width, .. } => match *byte_width {
                    1 => 1,
                    2 => 2,
                    3..=4 => 4,
                    _ => 8,
                },
                HirType::FloatBinary { .. }
                | HirType::FloatDecimal { .. }
                | HirType::Pointer
                | HirType::ProgramPointer
                | HirType::Index
                | HirType::ObjectRef { .. } => {
                    let sz = ty.static_byte_size();
                    if sz > 8 { 8 } else { sz }
                }
                HirType::National { .. } | HirType::NationalEdited { .. } => 2,
                _ => 1,
            },
        }
    }
}

/// Collected ISO Data Division `VALIDATE` metadata for a single [`DataItemId`].
#[derive(Debug, Clone, Default)]
pub struct DataValidationRule {
    /// Entry-level `DESTINATION`, `DEFAULT`, `PRESENT WHEN`, `INVALID WHEN`, and `VALIDATE-STATUS` clauses.
    pub spec: Option<coblang_syntax::ast::DataValidationSpec>,
    /// Indices into `SolvedDataLayout::conditions_88` marked `VALID`.
    pub valid_88_indices: Vec<usize>,
    /// Indices into `SolvedDataLayout::conditions_88` marked `INVALID`.
    pub invalid_88_indices: Vec<usize>,
}

/// Output of Data Division layout analysis for a single program/function/method scope.
#[derive(Debug, Default)]
pub struct SolvedDataLayout {
    /// All resolved `HirDataItem`s in declaration + synthesized-index order.
    pub items: Vec<HirDataItem>,
    /// Multi-occurrence table-format `VALUES` lists indexed by [`DataItemId`].
    pub table_init_values: std::collections::BTreeMap<DataItemId, Vec<HirConstValue>>,
    /// All resolved level-`88` condition predicates.
    pub conditions_88: Condition88List,
    /// File connector record bindings `(file_name_sym, FileConnectorId, Vec<DataItemId>, max_bytes, span)`.
    pub fd_bindings: Vec<(SymbolId, FileConnectorId, Vec<DataItemId>, u32, SourceSpan)>,
    /// Preloaded `IS GLOBAL` [`coblang_hir::HirFileConnector`]s inherited from enclosing programs.
    pub inherited_files: Vec<coblang_hir::HirFileConnector>,
    /// Synthesized per-FD `(FileConnectorId, DataItemId)` `LINAGE-COUNTER` special registers.
    pub fd_linage_counters: Vec<(FileConnectorId, DataItemId)>,
    /// Synthesized per-RD `(page_counter, line_counter, print_switch)` `DataItemId` triples.
    pub rd_special_regs: Vec<(DataItemId, DataItemId, DataItemId)>,
    /// Mapped `(rd_idx, group_entry_idx) -> DataItemId` for `REPORT SECTION` entries.
    pub report_entry_items: std::collections::BTreeMap<(usize, usize), DataItemId>,
    /// Data items carrying `IS SPECIAL-NAMES {CRT STATUS | CURSOR}`.
    pub special_names_role_items: Vec<(coblang_syntax::ast::SpecialNamesDataRole, DataItemId)>,
    /// Per-item ISO Data Division `VALIDATE` rules indexed by [`DataItemId`].
    pub validation_rules: std::collections::BTreeMap<DataItemId, DataValidationRule>,
    /// Data items declared with `ANY LENGTH` or `DYNAMIC LENGTH`.
    pub dynamic_length_items: BTreeSet<DataItemId>,
    /// Static upper occurrence bound per `INDEXED BY` [`DataItemId`].
    pub indexed_by_max: std::collections::BTreeMap<DataItemId, u32>,
    /// Recorded `IS TYPEDEF` template entry slices indexed by canonical/original [`SymbolId`].
    pub typedefs: std::collections::BTreeMap<SymbolId, Vec<DataEntry>>,
    /// Deferred `(table_item_id, dim_idx, occurs_clause)` records resolved after all items exist.
    pending_occurs: Vec<(DataItemId, usize, OccursClause)>,
}

/// Tracks whether a group has already closed a subordinate variably-sized `OCCURS DEPENDING ON` child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VariableChildState {
    /// No subordinate variably-sized ODO child has been closed yet.
    StaticSoFar,
    /// Undiagnosed subordinate variably-sized ODO child anchored at `SourceSpan`.
    SeenVariableChild(SourceSpan),
    /// Subordinate variably-sized ODO child already diagnosed for a following sibling.
    DiagnosedVariableChild,
}

impl VariableChildState {
    /// Returns `true` when any subordinate variable-length ODO child has been seen.
    #[must_use]
    const fn is_variable(self) -> bool {
        !matches!(self, Self::StaticSoFar)
    }

    /// Records an ODO child span if still in `StaticSoFar`.
    ///
    /// # Arguments
    ///
    /// * `odo_span` - Source span of the first subordinate ODO child.
    #[must_use]
    const fn record_odo(self, odo_span: SourceSpan) -> Self {
        match self {
            Self::StaticSoFar => Self::SeenVariableChild(odo_span),
            other => other,
        }
    }
}

/// Active ancestor stack frame during hierarchical `01`..`49` layout traversal.
#[derive(Debug, Clone)]
struct AncestorFrame {
    /// Numeric hierarchy level (`1`..=`49`).
    level: u8,
    /// `DataItemId` of the group item.
    item_id: DataItemId,
    /// Optional group name symbol (for qualification).
    name: Option<SymbolId>,
    /// Optional explicit/inherited `USAGE` on the group.
    usage: Option<UsageKind>,
    /// Optional explicit/inherited `SIGN` clause on the group.
    sign: Option<coblang_syntax::ast::SignClause>,
    /// Inherited `SYNCHRONIZED` mode on the group.
    sync: SyncAlignment,
    /// Maximum `SYNCHRONIZED` byte alignment of descendants when this group has its own `OCCURS`.
    occurs_sync_align: u32,
    /// Inherited `GLOBAL` visibility.
    visibility: GlobalVisibility,
    /// Whether this group or an ancestor carries `REDEFINES`.
    under_redefines: bool,
    /// Whether this group or an ancestor carries `OCCURS DEPENDING ON`.
    under_odo: bool,
    /// Accumulated table dimensions above children.
    dims: Vec<HirOccursDim>,
    /// Starting byte offset of this group within its `01` record.
    start_offset: u32,
    /// Current high-water byte offset inside this group.
    cursor_offset: u32,
    /// Whether this group itself carries `OCCURS DEPENDING ON`.
    has_own_odo: bool,
    /// Span of this group's own `OCCURS` clause, if present.
    own_occurs_span: Option<SourceSpan>,
    /// Optional `(value_span, byte_len)` for post-close group `VALUE` length validation.
    group_value_len_check: Option<(SourceSpan, usize)>,
    /// Subordinate variably-sized ODO child state inside this group.
    variable_child_state: VariableChildState,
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
        dialect,
        symtab,
        interner,
        sink,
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
/// * `dialect` - Active [`DialectConfig`].
/// * `symtab` - Shared [`SymbolTable`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
#[expect(
    clippy::too_many_arguments,
    reason = "Core Data Division layout entry point threading preloaded layout + compiler tables."
)]
pub fn solve_data_division_with_preload(
    mut out: SolvedDataLayout,
    data: &DataDivision,
    scope: ScopeId,
    pic_ctx: PictureContext,
    dialect: &DialectConfig,
    symtab: &mut SymbolTable,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<SolvedDataLayout> {
    symtab.inject_special_registers(scope, &mut out.items, interner)?;
    symtab.inject_custom_registers(scope, &dialect.custom_registers, &mut out.items, interner)?;
    for dreg in &dialect.disabled_registers {
        if let Ok(dsym) = interner.intern(dreg) {
            symtab.evict_synthesized_register_chain(scope, dsym, &out.items);
        }
    }
    let has_linage_fd = data.file_section.iter().any(|fd| fd.linage.is_some());
    let lc_sym = interner.intern("LINAGE-COUNTER")?;
    if has_linage_fd && let Some(sc) = symtab.scope_mut(scope) {
        let _ = sc.by_name.remove(&lc_sym);
    }

    for fd in &data.file_section {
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
            register_fd_linage_counter(fd, fc_id, lc_sym, scope, &mut out, symtab);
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
        solve_entry_slice(&fd.records, &mut out, &mut ctx);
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

    crate::m18_report::solve_report_section_storage(
        &data.report_section,
        scope,
        pic_ctx,
        dialect,
        &mut out,
        symtab,
        interner,
        sink,
    )?;

    resolve_odo_targets(data, scope, &mut out, dialect, symtab, interner, sink);
    Ok(out)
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
fn register_fd_linage_counter(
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

/// Bundled context for laying out one storage section's `DataEntry` slice.
pub(crate) struct SectionLayoutCtx<'a> {
    /// Owning scope ID.
    pub(crate) scope: ScopeId,
    /// Active storage section.
    pub(crate) section: HirStorageSection,
    /// Optional enclosing `FD`/`SD` or `RD` qualifier.
    pub(crate) file_qual: Option<SymbolId>,
    /// Inherited `GLOBAL` visibility from `FD` / `RD`.
    pub(crate) inherited_global: GlobalVisibility,
    /// `DECIMAL-POINT` & `CURRENCY` context.
    pub(crate) pic_ctx: PictureContext,
    /// Active dialect configuration.
    pub(crate) dialect: &'a DialectConfig,
    /// Symbol table.
    pub(crate) symtab: &'a mut SymbolTable,
    /// Symbol interner.
    pub(crate) interner: &'a mut SymbolInterner,
    /// Diagnostic sink.
    pub(crate) sink: &'a mut DiagnosticSink,
}

/// Lays out a contiguous slice of `DataEntry` declarations within a single section.
///
/// # Arguments
///
/// * `entries` - Slice of AST entries.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
fn solve_entry_slice(
    entries: &[DataEntry],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let _ = solve_entry_slice_with_ids(entries, out, ctx);
}

/// Attempts to handle `TYPEDEF`, `TYPE`, or `SAME AS` role on `entries[idx]`, returning the next cursor index if handled.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `idx` - Current entry index.
/// * `anchors` - `(&mut current_01_root, &mut current_renames_anchor, &mut last_conditional_item)` tuple.
/// * `mapped_slot` - Output mapped `DataItemId` slot for `idx`.
/// * `stack` - Open ancestor stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
fn try_dispatch_type_role_entry(
    entries: &[DataEntry],
    idx: usize,
    anchors: (
        &mut Option<DataItemId>,
        &mut Option<DataItemId>,
        &mut Option<(DataItemId, GlobalVisibility)>,
    ),
    mapped_slot: Option<&mut Option<DataItemId>>,
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<usize> {
    let entry = entries.get(idx)?;
    let (current_01_root, current_renames_anchor, last_conditional_item) = anchors;
    match entry.flags.type_role {
        coblang_syntax::ast::TypeRole::DataInstance => None,
        coblang_syntax::ast::TypeRole::Typedef => {
            close_stack_to_level(stack, 1, &mut out.items, ctx);
            let span_end = collect_typedef_template(entries, idx, out, ctx);
            *last_conditional_item = None;
            Some(span_end)
        }
        coblang_syntax::ast::TypeRole::TypeInstance(type_sym) => {
            if let Some(expanded) = instantiate_typedef_entries(entry, type_sym, out, ctx) {
                let close_lvl = match entry.level {
                    LevelNumber::Hierarchy(lvl) => lvl,
                    _ => 1,
                };
                close_stack_to_level(stack, close_lvl, &mut out.items, ctx);
                let sub_ids = solve_entry_slice_with_ids(&expanded, out, ctx);
                if let Some(Some(first_id)) = sub_ids.first().copied() {
                    if entry.level == LevelNumber::Hierarchy(1) {
                        *current_01_root = Some(first_id);
                        *current_renames_anchor = Some(first_id);
                    } else if entry.level == LevelNumber::Independent77 {
                        *current_renames_anchor = Some(first_id);
                    }
                    if let Some(slot) = mapped_slot {
                        *slot = Some(first_id);
                    }
                }
            }
            Some(idx + 1)
        }
        coblang_syntax::ast::TypeRole::SameAs(ref path) => {
            let is_grp_bad = matches!(
                entry.level,
                LevelNumber::Hierarchy(lvl) if has_subordinate_hierarchy_child(entries, idx, lvl)
            );
            if let Some(same_id) = handle_same_as_entry(entry, path, is_grp_bad, stack, out, ctx) {
                if entry.level == LevelNumber::Hierarchy(1) {
                    *current_01_root = Some(same_id);
                    *current_renames_anchor = Some(same_id);
                } else if entry.level == LevelNumber::Independent77 {
                    *current_renames_anchor = Some(same_id);
                }
                if let Some(slot) = mapped_slot {
                    *slot = Some(same_id);
                }
            }
            Some(idx + 1)
        }
    }
}

/// Lays out `entries` and returns the allocated `Option<DataItemId>` for each entry index.
///
/// # Arguments
///
/// * `entries` - Slice of AST entries.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
pub(crate) fn solve_entry_slice_with_ids(
    entries: &[DataEntry],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Vec<Option<DataItemId>> {
    let mut stack: Vec<AncestorFrame> = Vec::new();
    let mut current_01_root: Option<DataItemId> = None;
    let mut current_renames_anchor: Option<DataItemId> = None;
    let mut last_conditional_item: Option<(DataItemId, GlobalVisibility)> = None;
    let mut mapped_ids = vec![None; entries.len()];
    let mut idx = 0_usize;

    while let Some(entry) = entries.get(idx) {
        check_duplicate_clauses(entry, ctx.sink);
        if let Some(next_idx) = try_dispatch_type_role_entry(
            entries,
            idx,
            (
                &mut current_01_root,
                &mut current_renames_anchor,
                &mut last_conditional_item,
            ),
            mapped_ids.get_mut(idx),
            &mut stack,
            out,
            ctx,
        ) {
            idx = next_idx;
            continue;
        }

        match entry.level {
            LevelNumber::Constant78 => {
                handle_constant_78(entry, ctx);
                last_conditional_item = None;
            }
            LevelNumber::Condition88 => {
                handle_condition_88(entry, last_conditional_item, &stack, out, ctx);
            }
            LevelNumber::Renames66 => {
                close_stack_to_level(&mut stack, 2, &mut out.items, ctx);
                handle_renames_66(entry, current_01_root, current_renames_anchor, out, ctx);
                last_conditional_item = None;
            }
            LevelNumber::Independent77 => {
                close_stack_to_level(&mut stack, 1, &mut out.items, ctx);
                current_01_root = None;
                if next_non_88_is_subordinate(entries, idx) {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(entry.span),
                        String::from(
                            "level `77` item must be elementary and cannot have subordinate items",
                        ),
                    ));
                }
                let (id, vis) =
                    instantiate_hierarchy_or_77(entry, (77, false, 1), &mut stack, out, ctx);
                current_renames_anchor = Some(id);
                record_entry_post_hooks(entry, id, out, ctx);
                last_conditional_item = Some((id, vis));
                if let Some(slot) = mapped_ids.get_mut(idx) {
                    *slot = Some(id);
                }
            }
            LevelNumber::Hierarchy(lvl) => {
                if entry.flags.residency == ResidencyKind::CompileTimeConstant {
                    close_stack_to_level(&mut stack, 1, &mut out.items, ctx);
                    handle_constant_78(entry, ctx);
                    last_conditional_item = None;
                    idx += 1;
                    continue;
                }
                close_and_validate_hierarchy_level(
                    lvl,
                    entry.span,
                    &mut stack,
                    &mut out.items,
                    ctx,
                );
                let is_group = has_subordinate_hierarchy_child(entries, idx, lvl);
                let occ_sync = if is_group && entry.occurs.is_some() {
                    peek_occurs_group_sync_align(entries, idx, lvl, &stack, ctx)
                } else {
                    1
                };
                let (id, vis) = instantiate_hierarchy_or_77(
                    entry,
                    (lvl, is_group, occ_sync),
                    &mut stack,
                    out,
                    ctx,
                );
                record_entry_post_hooks(entry, id, out, ctx);
                if lvl == 1 {
                    current_01_root = Some(id);
                    current_renames_anchor = Some(id);
                }
                last_conditional_item = Some((id, vis));
                if let Some(slot) = mapped_ids.get_mut(idx) {
                    *slot = Some(id);
                }
            }
        }
        idx += 1;
    }

    close_stack_to_level(&mut stack, 1, &mut out.items, ctx);
    mapped_ids
}

/// Closes open group frames `>= lvl` and emits non-matching level or missing-`01` diagnostics.
///
/// # Arguments
///
/// * `lvl` - Incoming hierarchy level (`1`..=`49`).
/// * `span` - Entry span.
/// * `stack` - Open ancestor stack.
/// * `items` - Program `HirDataItem` arena.
/// * `ctx` - Layout context.
fn close_and_validate_hierarchy_level(
    lvl: u8,
    span: SourceSpan,
    stack: &mut Vec<AncestorFrame>,
    items: &mut [HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let popped_deeper = lvl > 1 && stack.last().is_some_and(|top| top.level > lvl);
    let had_matching_level = stack.iter().any(|f| f.level == lvl);
    close_stack_to_level(stack, lvl, items, ctx);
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
fn record_entry_post_hooks(
    entry: &DataEntry,
    id: DataItemId,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if let Some(sn_role) = entry.flags.special_names_role {
        validate_and_record_special_names_role(entry, sn_role, id, out, ctx);
    }
    if let Some(val_spec) = &entry.flags.validation {
        out.validation_rules.entry(id).or_default().spec = Some((**val_spec).clone());
    }
}

/// Collects an `01 ... IS TYPEDEF` entry and its subordinate children into `out.typedefs`, returning the next index.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `start_idx` - Index of the `TYPEDEF` root entry.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn collect_typedef_template(
    entries: &[DataEntry],
    start_idx: usize,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> usize {
    let Some(root) = entries.get(start_idx) else {
        return start_idx + 1;
    };
    let root_lvl = match root.level {
        LevelNumber::Hierarchy(l) => l,
        _ => 1,
    };
    if root_lvl != 1 {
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
            LevelNumber::Hierarchy(l) if l > root_lvl => end += 1,
            _ => break,
        }
    }
    if let DataEntryName::Named(sym) = root.name {
        let slice = entries.get(start_idx..end).unwrap_or(&[]).to_vec();
        out.typedefs.insert(sym, slice);
    }
    end
}

/// Expands a `TYPE typedef-name` instance entry using the recorded `out.typedefs` template.
///
/// # Arguments
///
/// * `entry` - Instantiating [`DataEntry`].
/// * `type_sym` - Referenced `TYPEDEF` [`SymbolId`].
/// * `out` - Current [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn instantiate_typedef_entries(
    entry: &DataEntry,
    type_sym: SymbolId,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<Vec<DataEntry>> {
    let Some(tpl) = out.typedefs.get(&type_sym) else {
        let lbl = ctx.interner.resolve_original(type_sym).unwrap_or("typedef");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(entry.span),
            format!("undefined `TYPEDEF` `{lbl}`"),
        ));
        return None;
    };
    let tpl_root = tpl.first()?;
    let mut root_clone = tpl_root.clone();
    root_clone.level = entry.level;
    root_clone.name = entry.name;
    root_clone.span = entry.span;
    root_clone.flags.type_role = coblang_syntax::ast::TypeRole::DataInstance;
    root_clone.flags.external.clone_from(&entry.flags.external);
    root_clone.flags.global = entry.flags.global;
    root_clone.flags.residency = entry.flags.residency;
    if entry.occurs.is_some() {
        root_clone.occurs.clone_from(&entry.occurs);
    }
    if entry.value.is_some() {
        root_clone.value.clone_from(&entry.value);
    }
    if entry.redefines.is_some() {
        root_clone.redefines = entry.redefines;
    }
    let base_delta = match entry.level {
        LevelNumber::Hierarchy(l) => l.saturating_sub(1),
        _ => 0,
    };
    let mut expanded = Vec::with_capacity(tpl.len());
    expanded.push(root_clone);
    for child in tpl.get(1..).unwrap_or(&[]) {
        let mut ch = child.clone();
        if let LevelNumber::Hierarchy(cl) = ch.level {
            ch.level = LevelNumber::Hierarchy(cl.saturating_add(base_delta).min(49));
        }
        expanded.push(ch);
    }
    Some(expanded)
}

/// Validates and instantiates a `SAME AS` entry (`syn_definition/0059`).
///
/// # Arguments
///
/// * `entry` - Source [`DataEntry`] carrying `SAME AS`.
/// * `path` - Qualified target data-name path.
/// * `has_subordinate` - `true` if illegally followed by subordinate entries.
/// * `stack` - Open ancestor stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn handle_same_as_entry(
    entry: &DataEntry,
    path: &[SymbolId],
    has_subordinate: bool,
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<DataItemId> {
    if ctx
        .dialect
        .feature_rules
        .get("same-as-clause")
        .is_some_and(|d| {
            matches!(
                d,
                coblang_diag::FeatureDisposition::Error
                    | coblang_diag::FeatureDisposition::Unconformable
            )
        })
        && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(entry.span),
            String::from("`SAME AS` clause does not conform to active dialect"),
        ));
    }
    if let LevelNumber::Hierarchy(lvl) = entry.level {
        close_stack_to_level(stack, lvl, &mut out.items, ctx);
    } else {
        close_stack_to_level(stack, 1, &mut out.items, ctx);
    }
    if has_subordinate {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("entry following `SAME AS` may not be subordinate to it"),
        ));
    }
    if entry.picture.is_some()
        || entry.usage.is_some()
        || entry.occurs.is_some()
        || entry.value.is_some()
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("illegal combination of `SAME AS` with other clauses"),
        ));
    }
    let (&base, quals) = path.split_first()?;
    if quals.is_empty() && entry.name == DataEntryName::Named(base) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("item may not reference itself in `SAME AS`"),
        ));
        return None;
    }
    let Some(ResolvedSymbol::DataItem(tid)) =
        ctx.symtab
            .resolve_symbol(ctx.scope, base, quals, entry.span, ctx.interner, ctx.sink)
    else {
        return None;
    };
    let target_ty = out.items.get(tid.as_u32() as usize)?.ty.clone();
    if entry.level == LevelNumber::Independent77 && matches!(target_ty, HirType::Group { .. }) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("elementary item expected for level `77` `SAME AS`"),
        ));
        return None;
    }
    let parent_frame = stack.last().cloned();
    let base_off = parent_frame.as_ref().map_or(0, |f| f.cursor_offset);
    let vis = if entry.flags.global == GlobalVisibility::Global
        || ctx.inherited_global == GlobalVisibility::Global
    {
        GlobalVisibility::Global
    } else {
        parent_frame
            .as_ref()
            .map_or(GlobalVisibility::Local, |f| f.visibility)
    };
    let quals_out = build_qualifiers(stack, ctx.file_qual);
    let id = record_data_item(
        entry,
        (parent_frame.as_ref().map(|f| f.item_id), vis),
        &target_ty,
        (base_off, 1, None),
        (
            parent_frame
                .as_ref()
                .map_or_else(Vec::new, |f| f.dims.clone()),
            quals_out,
        ),
        out,
        ctx,
    );
    if let Some(top) = stack.last_mut() {
        top.cursor_offset = top
            .cursor_offset
            .max(base_off.saturating_add(target_ty.static_byte_size()));
    }
    Some(id)
}

/// Scans subordinate descendants of `entries[idx]` to determine the maximum `SYNCHRONIZED` alignment inside an `OCCURS` group.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `idx` - Group entry index.
/// * `group_lvl` - Numeric group level (`1`..=`49`).
/// * `stack` - Enclosing ancestor stack.
/// * `ctx` - Layout context.
#[must_use]
fn peek_occurs_group_sync_align(
    entries: &[DataEntry],
    idx: usize,
    group_lvl: u8,
    stack: &[AncestorFrame],
    ctx: &SectionLayoutCtx<'_>,
) -> u32 {
    let sync_rule = SyncDialectRule::from_dialect_config(ctx.dialect);
    if matches!(sync_rule, SyncDialectRule::Ignored) {
        return 1;
    }
    let init_usage = entries
        .get(idx)
        .and_then(|e| e.usage.clone())
        .or_else(|| stack.last().and_then(|f| f.usage.clone()));
    let init_sync = entries.get(idx).map_or(SyncAlignment::Unsynchronized, |e| {
        if e.sync == SyncAlignment::Unsynchronized {
            stack
                .last()
                .map_or(SyncAlignment::Unsynchronized, |f| f.sync)
        } else {
            e.sync
        }
    });
    let mut sub_stack: Vec<(u8, Option<UsageKind>, SyncAlignment)> =
        vec![(group_lvl, init_usage, init_sync)];
    let mut max_align = 1_u32;
    let mut scan = idx + 1;
    while let Some(ch) = entries.get(scan) {
        match ch.level {
            LevelNumber::Condition88 | LevelNumber::Constant78 => {
                scan += 1;
            }
            LevelNumber::Hierarchy(cl) if cl > group_lvl => {
                while sub_stack.last().is_some_and(|&(pl, _, _)| pl >= cl) {
                    let _ = sub_stack.pop();
                }
                let p_usage = sub_stack.last().and_then(|(_, u, _)| u.clone());
                let p_sync = sub_stack
                    .last()
                    .map_or(SyncAlignment::Unsynchronized, |&(_, _, s)| s);
                let eff_usage = ch.usage.clone().or(p_usage);
                let eff_sync = if ch.sync == SyncAlignment::Unsynchronized {
                    p_sync
                } else {
                    ch.sync
                };
                if has_subordinate_hierarchy_child(entries, scan, cl) {
                    sub_stack.push((cl, eff_usage, eff_sync));
                } else if eff_sync != SyncAlignment::Unsynchronized {
                    let mut dummy_sink = DiagnosticSink::new(coblang_diag::WarningPolicy::new(), 0);
                    let raw_pic = ch.picture.and_then(|(sym, sp)| {
                        ctx.interner.resolve_original(sym).ok().map(|s| (s, sp))
                    });
                    let clauses = ElementaryClauses {
                        raw_pic,
                        entry_span: ch.span,
                        pic_ctx: ctx.pic_ctx,
                        usage: eff_usage.as_ref(),
                        sign_clause: ch.sign,
                        justified: ch.justified,
                        blank_zero: ch.blank_when_zero,
                    };
                    let ty = compile_elementary_type(&clauses, ctx.dialect, &mut dummy_sink);
                    max_align = max_align.max(sync_rule.alignment_for_item(
                        eff_sync,
                        eff_usage.as_ref(),
                        &ty,
                    ));
                }
                scan += 1;
            }
            _ => break,
        }
    }
    max_align
}

/// Emits dialect-governed error or warning when a subordinate entry jumps to a level `lvl` not previously open on the hierarchy stack.
///
/// # Arguments
///
/// * `lvl` - Non-matching hierarchy level (`2`..=`49`).
/// * `span` - Entry span.
/// * `ctx` - Layout context.
fn emit_non_matching_level_diagnostic(lvl: u8, span: SourceSpan, ctx: &mut SectionLayoutCtx<'_>) {
    let default_disp = match ctx.dialect.base_dialect {
        Dialect::Cobol2023 => coblang_diag::FeatureDisposition::Ignore,
        Dialect::Gnu | Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 => {
            coblang_diag::FeatureDisposition::Error
        }
        _ => coblang_diag::FeatureDisposition::Warning,
    };
    let disp = ctx
        .dialect
        .feature_rules
        .get("relax-level-hierarchy")
        .copied()
        .unwrap_or(default_disp);
    match disp {
        coblang_diag::FeatureDisposition::Error
        | coblang_diag::FeatureDisposition::Unconformable => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("no previous data item of level {lvl:02}"),
            ));
        }
        coblang_diag::FeatureDisposition::Ok
        | coblang_diag::FeatureDisposition::Warning
        | coblang_diag::FeatureDisposition::Archaic
        | coblang_diag::FeatureDisposition::Obsolete => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                format!("no previous data item of level {lvl:02}"),
            ));
        }
        coblang_diag::FeatureDisposition::Ignore => {}
    }
}

/// Validates and records an `IS SPECIAL-NAMES CRT STATUS` / `CURSOR` data-item role.
///
/// # Arguments
///
/// * `entry` - Declaring [`DataEntry`].
/// * `sn_role` - Special-names role (`CrtStatus` vs `Cursor`).
/// * `id` - Solved [`DataItemId`].
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn validate_and_record_special_names_role(
    entry: &DataEntry,
    sn_role: coblang_syntax::ast::SpecialNamesDataRole,
    id: DataItemId,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if out
        .special_names_role_items
        .iter()
        .any(|(r, _)| *r == sn_role)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("duplicate `IS SPECIAL-NAMES` register clause"),
        ));
    }
    if sn_role == coblang_syntax::ast::SpecialNamesDataRole::CrtStatus
        && let Some(item) = out.items.get(id.as_u32() as usize)
    {
        validate_crt_status_item_type(&item.ty, entry.span, ctx.sink);
    }
    out.special_names_role_items.push((sn_role, id));
}

/// Validates that a `CRT STATUS` item is either 3..=4 byte alphanumeric/group or >= 4 digit numeric.
///
/// # Arguments
///
/// * `ty` - Solved [`HirType`] of the `CRT STATUS` item.
/// * `span` - Diagnostic span.
/// * `sink` - Diagnostic sink.
pub(crate) fn validate_crt_status_item_type(
    ty: &HirType,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    match ty {
        HirType::ZonedDecimal { digits, .. }
        | HirType::PackedDecimal { digits, .. }
        | HirType::BinaryInt { digits, .. } => {
            if digits.get() < 4 {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(span),
                    String::from("numeric `CRT STATUS` item must have at least 4 digits"),
                ));
            }
        }
        HirType::Alphanumeric { byte_len, .. } | HirType::AlphanumericEdited { byte_len, .. } => {
            if !(3..=4).contains(byte_len) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(span),
                    String::from("`CRT STATUS` item must be 3 or 4 characters long"),
                ));
            }
        }
        HirType::Group {
            static_byte_len, ..
        } => {
            if *static_byte_len > 0 && !(3..=4).contains(static_byte_len) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(span),
                    String::from("`CRT STATUS` group item must be 3 or 4 characters long"),
                ));
            }
        }
        _ => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from("`CRT STATUS` item must be alphanumeric or numeric"),
            ));
        }
    }
}

/// Checks `entry.clause_counts` for duplicate `PIC`, `USAGE`, `OCCURS`, `VALUE`, or `REDEFINES` clauses.
///
/// # Arguments
///
/// * `entry` - Parsed data entry.
/// * `sink` - Diagnostic sink.
fn check_duplicate_clauses(entry: &DataEntry, sink: &mut DiagnosticSink) {
    let counts = entry.clause_counts;
    let pic_sp = entry.picture.map_or(entry.span, |(_, sp)| sp);
    for (cnt, name, sp) in [
        (counts.pic_count, "PICTURE", pic_sp),
        (counts.usage_count, "USAGE", entry.span),
        (counts.occurs_count, "OCCURS", entry.span),
        (counts.value_count, "VALUE", entry.span),
        (counts.redefines_count, "REDEFINES", entry.span),
    ] {
        if cnt > 1 {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                format!("duplicate `{name}` clause in data description entry"),
            ));
        }
    }
}

/// Emits level-root and `SYNCHRONIZED LEFT/RIGHT` pre-checks before instantiating a data entry.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `lvl` - Numeric level (`1`..=`49` or `77`).
/// * `has_parent` - Whether an ancestor group frame is currently open.
/// * `ctx` - Section layout context.
fn validate_entry_pre_checks(
    entry: &DataEntry,
    lvl: u8,
    has_parent: bool,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if !has_parent
        && (2..=49).contains(&lvl)
        && ctx.dialect.base_dialect == Dialect::Gnu
        && entry.span.expansion_id != coblang_common::ExpansionId::ROOT
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level number of hierarchy root must begin with `01` or `77`"),
        ));
    }
    if matches!(
        entry.sync,
        SyncAlignment::SyncLeft | SyncAlignment::SyncRight
    ) && ctx.dialect.base_dialect == Dialect::Gnu
    {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(entry.span),
            String::from("`SYNCHRONIZED LEFT/RIGHT` is not implemented"),
        ));
    }
}

/// Resolves `(inherited_usage, inherited_sign, inherited_sync, visibility)` from `entry` and `parent_frame`.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `parent_frame` - Enclosing group frame, if any.
/// * `sec_global` - Section-level `GLOBAL` visibility.
#[must_use]
fn resolve_inherited_entry_attrs(
    entry: &DataEntry,
    parent_frame: Option<&AncestorFrame>,
    sec_global: GlobalVisibility,
) -> (
    Option<UsageKind>,
    Option<coblang_syntax::ast::SignClause>,
    SyncAlignment,
    GlobalVisibility,
) {
    let usage = entry
        .usage
        .clone()
        .or_else(|| parent_frame.and_then(|f| f.usage.clone()));
    let sign = entry.sign.or_else(|| parent_frame.and_then(|f| f.sign));
    let sync = if entry.sync == SyncAlignment::Unsynchronized {
        parent_frame.map_or(SyncAlignment::Unsynchronized, |f| f.sync)
    } else {
        entry.sync
    };
    let vis = if entry.flags.global == GlobalVisibility::Global
        || sec_global == GlobalVisibility::Global
    {
        GlobalVisibility::Global
    } else {
        parent_frame.map_or(GlobalVisibility::Local, |f| f.visibility)
    };
    (usage, sign, sync, vis)
}

/// Instantiates a `01`..`49` or `77` [`HirDataItem`], computing offsets, `REDEFINES`, `OCCURS`, and `VALUE` checks.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `lvl_shape` - `(lvl, is_group, occurs_sync_align)` tuple.
/// * `stack` - Open ancestor group stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
fn instantiate_hierarchy_or_77(
    entry: &DataEntry,
    lvl_shape: (u8, bool, u32),
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> (DataItemId, GlobalVisibility) {
    let (lvl, is_group, occurs_sync_align) = lvl_shape;
    check_odo_variably_located_sibling(entry, stack.last_mut(), ctx);
    let parent_frame = stack.last().cloned();
    let (inherited_usage, inherited_sign, inherited_sync, visibility) =
        resolve_inherited_entry_attrs(entry, parent_frame.as_ref(), ctx.inherited_global);
    validate_entry_pre_checks(entry, lvl, parent_frame.is_some(), ctx);

    let (redef_target, base_offset) = resolve_redefines_and_offset(
        entry,
        lvl,
        parent_frame.as_ref(),
        &out.items,
        &out.dynamic_length_items,
        ctx,
    );
    let under_redef =
        redef_target.is_some() || parent_frame.as_ref().is_some_and(|f| f.under_redefines);
    let has_own_odo = entry
        .occurs
        .as_ref()
        .is_some_and(|o| o.depending_on.is_some());
    if redef_target.is_some() && has_own_odo && !is_group {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`REDEFINES` item cannot have variable length (`OCCURS DEPENDING ON`)"),
        ));
    }
    let under_odo = has_own_odo || parent_frame.as_ref().is_some_and(|f| f.under_odo);

    validate_occurs_rules(entry, lvl, is_group, parent_frame.as_ref(), ctx);
    let ty = build_entry_hir_type(
        entry,
        is_group,
        has_own_odo,
        inherited_usage.as_ref(),
        inherited_sign,
        ctx,
    );
    let aligned_offset = if is_group && occurs_sync_align > 1 {
        align_offset_up(base_offset, occurs_sync_align)
    } else {
        apply_sync_alignment(
            base_offset,
            inherited_sync,
            inherited_usage.as_ref(),
            &ty,
            ctx.dialect,
        )
    };
    let qualifiers = build_qualifiers(stack, ctx.file_qual);
    let (mut dims, occurs_mult) =
        compute_entry_dims(entry, ty.static_byte_size(), parent_frame.as_ref());

    let item_id = record_data_item(
        entry,
        (parent_frame.as_ref().map(|f| f.item_id), visibility),
        &ty,
        (aligned_offset, occurs_mult, redef_target),
        (dims.clone(), qualifiers.clone()),
        out,
        ctx,
    );
    attach_entry_indexed_by(entry, item_id, qualifiers, visibility, &mut dims, out, ctx);

    if let Some(val_clause) = &entry.value {
        validate_value_clause(
            (entry, val_clause),
            (&ty, &dims),
            is_group,
            under_redef,
            under_odo,
            ctx,
        );
    }

    push_group_frame_or_finalize_elementary(
        entry,
        (item_id, lvl, is_group, redef_target),
        (&ty, aligned_offset, occurs_mult, dims),
        (
            inherited_usage,
            inherited_sign,
            inherited_sync,
            occurs_sync_align,
            visibility,
        ),
        (under_redef, under_odo, has_own_odo),
        (stack, out),
        ctx,
    );

    (item_id, visibility)
}

/// Registers `INDEXED BY` items for `entry` after `item_id` has been allocated in `out.items`.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `item_id` - Allocated table [`DataItemId`].
/// * `qualifiers` - Ancestor qualifier chain.
/// * `visibility` - Effective `GLOBAL` visibility.
/// * `dims` - Mutable [`HirOccursDim`] list for `entry`.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
fn attach_entry_indexed_by(
    entry: &DataEntry,
    item_id: DataItemId,
    mut qualifiers: Vec<SymbolId>,
    visibility: GlobalVisibility,
    dims: &mut [HirOccursDim],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let Some(occ) = &entry.occurs else {
        return;
    };
    if occ.indexed_by.is_empty() {
        return;
    }
    if let DataEntryName::Named(tsym) = entry.name {
        qualifiers.insert(0, tsym);
    }
    let indexed_by = register_indexed_by(
        &occ.indexed_by,
        occ.span,
        (Some(item_id), &qualifiers, visibility),
        out,
        ctx,
    );
    if let OccursUpperBound::Bounded(m) = occ.max {
        for &idx_id in &indexed_by {
            out.indexed_by_max.insert(idx_id, m);
        }
    }
    if let Some(last_dim) = dims.last_mut() {
        last_dim.indexed_by.clone_from(&indexed_by);
    }
    if let Some(it) = out.items.get_mut(item_id.as_u32() as usize)
        && let Some(last_dim) = it.dimensions.last_mut()
    {
        last_dim.indexed_by = indexed_by;
    }
}

/// Pushes an [`AncestorFrame`] for a group item or finalizes offsets/REDEFINES for an elementary item.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `identity` - `(item_id, lvl, is_group, redef_target)` tuple.
/// * `sizing` - `(ty, aligned_offset, occurs_mult, dims)` tuple.
/// * `attrs` - `(inherited_usage, inherited_sign, inherited_sync, occurs_sync_align, visibility)` tuple.
/// * `flags` - `(under_redef, under_odo, has_own_odo)` tuple.
/// * `state` - `(stack, out)` mutable layout accumulators.
/// * `ctx` - Layout context.
fn push_group_frame_or_finalize_elementary(
    entry: &DataEntry,
    identity: (DataItemId, u8, bool, Option<DataItemId>),
    sizing: (&HirType, u32, u32, Vec<HirOccursDim>),
    attrs: (
        Option<UsageKind>,
        Option<coblang_syntax::ast::SignClause>,
        SyncAlignment,
        u32,
        GlobalVisibility,
    ),
    flags: (bool, bool, bool),
    state: (&mut Vec<AncestorFrame>, &mut SolvedDataLayout),
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (item_id, lvl, is_group, redef_target) = identity;
    let (ty, aligned_offset, occurs_mult, dims) = sizing;
    let (inherited_usage, inherited_sign, inherited_sync, occurs_sync_align, visibility) = attrs;
    let (under_redef, under_odo, has_own_odo) = flags;
    let (stack, out) = state;
    if is_group {
        let group_value_len_check = entry.value.as_ref().and_then(|vc| {
            vc.values.first().and_then(|vr| match &vr.low {
                ValueAtom::String { bytes, .. } => Some((vr.span, bytes.len())),
                _ => None,
            })
        });
        stack.push(AncestorFrame {
            level: lvl,
            item_id,
            name: match entry.name {
                DataEntryName::Named(s) => Some(s),
                DataEntryName::Filler => None,
            },
            usage: inherited_usage,
            sign: inherited_sign,
            sync: inherited_sync,
            occurs_sync_align,
            visibility,
            under_redefines: under_redef,
            under_odo,
            dims,
            start_offset: aligned_offset,
            cursor_offset: aligned_offset,
            has_own_odo,
            own_occurs_span: entry.occurs.as_ref().map(|o| o.span),
            group_value_len_check,
            variable_child_state: VariableChildState::StaticSoFar,
        });
    } else {
        let odo_anchor = entry.occurs.as_ref().map_or(entry.span, |o| o.span);
        finalize_elementary_entry_in_stack(
            (redef_target, lvl, entry.span, odo_anchor),
            (ty, aligned_offset, occurs_mult, has_own_odo),
            stack,
            out,
            ctx,
        );
    }
}

/// Applies `REDEFINES` size checks and updates the enclosing group's cursor/ODO state for an elementary item.
///
/// # Arguments
///
/// * `redef_meta` - `(redef_target, lvl, span, odo_anchor)` tuple.
/// * `sizing` - `(ty, aligned_offset, occurs_mult, has_own_odo)` tuple.
/// * `stack` - Active ancestor group stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn finalize_elementary_entry_in_stack(
    redef_meta: (Option<DataItemId>, u8, SourceSpan, SourceSpan),
    sizing: (&HirType, u32, u32, bool),
    stack: &mut [AncestorFrame],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (redef_target, lvl, span, odo_anchor) = redef_meta;
    let (ty, aligned_offset, occurs_mult, has_own_odo) = sizing;
    maybe_upgrade_ibm_comp_redefined_by_pointer(
        redef_target,
        ty,
        &mut out.items,
        ctx.dialect.base_dialect,
    );
    let total_sz = ty.static_byte_size().saturating_mul(occurs_mult);
    check_redefines_size(redef_target, lvl, total_sz, span, &out.items, ctx);
    if let Some(top) = stack.last_mut() {
        let end_off = aligned_offset.saturating_add(total_sz);
        if redef_target.is_none() || end_off > top.cursor_offset {
            top.cursor_offset = top.cursor_offset.max(end_off);
        }
        if has_own_odo {
            top.variable_child_state = top.variable_child_state.record_odo(odo_anchor);
        }
    }
}

/// Promotes a 4-byte `BINARY`/`COMP` item to 8-byte native full-range when redefined by `POINTER` under `-dialect ibm`.
///
/// # Arguments
///
/// * `redef_target` - Optional redefined [`DataItemId`].
/// * `redefining_ty` - Type of the redefining item.
/// * `items` - Solved [`HirDataItem`] table.
/// * `dialect` - Active base [`Dialect`].
fn maybe_upgrade_ibm_comp_redefined_by_pointer(
    redef_target: Option<DataItemId>,
    redefining_ty: &HirType,
    items: &mut [HirDataItem],
    dialect: Dialect,
) {
    if dialect != Dialect::Ibm
        || !matches!(redefining_ty, HirType::Pointer | HirType::ProgramPointer)
    {
        return;
    }
    if let Some(target) = redef_target.and_then(|tid| items.get_mut(tid.as_u32() as usize))
        && target.dimensions.is_empty()
        && let HirType::BinaryInt {
            byte_width: 4,
            digits,
            scale,
            sign,
            ..
        } = target.ty
    {
        target.ty = HirType::BinaryInt {
            byte_width: 8,
            digits,
            scale,
            sign,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        target.total_byte_size = 8;
    }
}

/// Returns `true` when `pic_str` consists purely of character (`X`/`A`) symbols and repetition counts.
///
/// # Arguments
///
/// * `pic_str` - Substituted `PICTURE` string.
#[must_use]
fn is_pure_char_picture(pic_str: &str) -> bool {
    let mut saw_xa = false;
    for b in pic_str.bytes() {
        match b.to_ascii_uppercase() {
            b'X' | b'A' => saw_xa = true,
            b'(' | b')' | b'0'..=b'9' => {}
            _ => return false,
        }
    }
    saw_xa
}

/// Computes the initial [`HirType`] for a group or elementary [`DataEntry`].
///
/// # Arguments
///
/// * `entry` - AST entry.
/// * `is_group` - Whether `entry` has subordinate children.
/// * `has_own_odo` - Whether `entry` carries `OCCURS DEPENDING ON`.
/// * `inherited_usage` - Effective `USAGE` clause.
/// * `inherited_sign` - Effective `SIGN` clause inherited from enclosing groups.
/// * `ctx` - Layout context.
fn build_entry_hir_type(
    entry: &DataEntry,
    is_group: bool,
    has_own_odo: bool,
    inherited_usage: Option<&UsageKind>,
    inherited_sign: Option<coblang_syntax::ast::SignClause>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirType {
    if is_group {
        if let Some((_, pic_sp)) = entry.picture {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(pic_sp),
                String::from("group item cannot have a `PICTURE` clause"),
            ));
        }
        HirType::Group {
            static_byte_len: 0,
            odo_presence: if has_own_odo {
                DynamicOdoPresence::HasDynamicOdo
            } else {
                DynamicOdoPresence::StaticSize
            },
        }
    } else {
        if entry.picture.is_none() && entry.clause_counts.pic_count > 0 {
            return HirType::Alphanumeric {
                byte_len: 1,
                justified: coblang_hir::JustifiedSpec::Left,
            };
        }
        if entry.picture.is_none()
            && inherited_usage.is_none()
            && entry.flags.residency != ResidencyKind::CompileTimeConstant
            && matches!(
                ctx.dialect.base_dialect,
                Dialect::Gnu
                    | Dialect::MicroFocus
                    | Dialect::Ibm
                    | Dialect::Acu
                    | Dialect::Bs2000
                    | Dialect::XOpen
            )
            && let Some(inferred_ty) = try_infer_implicit_picture_from_value(entry, ctx)
        {
            return inferred_ty;
        }
        let raw_pic_owned = entry.picture.map(|(sym, sp)| {
            let orig = ctx.interner.resolve_original(sym).unwrap_or("").to_owned();
            (substitute_picture_const_repetitions(&orig, sp, ctx), sp)
        });
        let raw_pic = raw_pic_owned.as_ref().map(|(s, sp)| (s.as_str(), *sp));
        let eff_usage = if entry.usage.is_none()
            && let Some((pic_s, pic_sp)) = raw_pic
            && is_pure_char_picture(pic_s)
            && inherited_usage.is_some_and(|u| {
                !matches!(
                    u,
                    UsageKind::Display
                        | UsageKind::National
                        | UsageKind::Utf8
                        | UsageKind::CompX
                        | UsageKind::CompN
                )
            }) {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(pic_sp),
                String::from("group `USAGE` ignored on character `PICTURE` item"),
            ));
            None
        } else {
            inherited_usage
        };
        let clauses = ElementaryClauses {
            raw_pic,
            entry_span: entry.span,
            pic_ctx: ctx.pic_ctx,
            usage: eff_usage,
            sign_clause: entry.sign,
            justified: entry.justified,
            blank_zero: entry.blank_when_zero,
        };
        let mut ty = compile_elementary_type(&clauses, ctx.dialect, ctx.sink);
        if entry.sign.is_none()
            && let Some(sc) = inherited_sign
            && let HirType::ZonedDecimal {
                sign: sign_slot @ coblang_hir::NumericSignSpec::EmbeddedTrailing,
                ..
            } = &mut ty
        {
            *sign_slot = crate::picture::map_sign_clause(sc);
        }
        ty
    }
}

/// Computes inherited + own `HirOccursDim` vector and static multiplier for `entry`.
///
/// # Arguments
///
/// * `entry` - AST entry.
/// * `elem_size` - Single-element byte size.
/// * `parent_frame` - Enclosing group frame, if any.
#[must_use]
fn compute_entry_dims(
    entry: &DataEntry,
    elem_size: u32,
    parent_frame: Option<&AncestorFrame>,
) -> (Vec<HirOccursDim>, u32) {
    let mut dims = parent_frame.map_or_else(Vec::new, |f| f.dims.clone());
    let mult = if let Some(occ) = &entry.occurs {
        let max_val = match occ.max {
            OccursUpperBound::Bounded(m) => m,
            OccursUpperBound::Unbounded => 1,
        };
        dims.push(HirOccursDim {
            min: occ.min,
            max: match occ.max {
                OccursUpperBound::Bounded(m) => m,
                OccursUpperBound::Unbounded => u32::MAX,
            },
            element_byte_stride: elem_size,
            depending_on: None,
            keys: Vec::new(),
            indexed_by: Vec::new(),
        });
        max_val.max(1)
    } else {
        1
    };
    (dims, mult)
}

/// Checks `-Wredefinition` and `TALLY`/custom-register rules when registering a named data item.
///
/// # Arguments
///
/// * `sym` - Item symbol.
/// * `item_id` - Allocated [`DataItemId`].
/// * `parent_id` - Optional parent group [`DataItemId`].
/// * `qualifiers` - Ancestor qualifier chain.
/// * `visibility` - Effective `GLOBAL` visibility.
/// * `span` - Entry span.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
#[expect(
    clippy::too_many_arguments,
    reason = "Bundles symbol, hierarchy, visibility, and layout state for redefinition checking."
)]
fn check_and_register_data_symbol(
    sym: SymbolId,
    item_id: DataItemId,
    parent_id: Option<DataItemId>,
    qualifiers: &[SymbolId],
    visibility: GlobalVisibility,
    span: SourceSpan,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let canon = ctx.interner.resolve_canonical(sym).unwrap_or("");
    let is_custom_reg = ctx.dialect.custom_registers.contains(canon);
    if canon == "TALLY"
        && ctx.dialect.base_dialect == Dialect::Ibm
        && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("cannot redefine special register `TALLY` in strict IBM dialect"),
        ));
    }
    let dup_sibling = out.items.iter().any(|it| {
        it.parent == parent_id
            && same_logical_section(it.section, ctx.section)
            && it.name == Some(sym)
    });
    let dup_same_quals = ctx
        .symtab
        .scope(ctx.scope)
        .and_then(|sc| sc.by_name.get(&sym))
        .is_some_and(|list| {
            list.iter().any(|cand| {
                cand.qualifiers == qualifiers
                    && !matches!(
                        cand.target,
                        ResolvedSymbol::DataItem(rid)
                            if out
                                .items
                                .get(rid.as_u32() as usize)
                                .is_some_and(|it| it.section == HirStorageSection::SpecialRegister)
                    )
            })
        });
    let dup_ancestor = qualifiers.contains(&sym);
    let shadows_custom_reg = parent_id.is_none() && is_custom_reg;
    if dup_sibling || dup_same_quals || dup_ancestor || shadows_custom_reg {
        let lbl = ctx.interner.resolve_original(sym).unwrap_or("item");
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0003Redefinition,
            WarningGroup::Redefinition,
            Some(span),
            format!("redefinition of `{lbl}`"),
        ));
    }
    if !is_custom_reg
        && let Some(sc) = ctx.symtab.scope_mut(ctx.scope)
        && let Some(existing) = sc.by_name.get_mut(&sym)
    {
        existing.retain(|cand| {
            !matches!(
                cand.target,
                ResolvedSymbol::DataItem(rid)
                    if out
                        .items
                        .get(rid.as_u32() as usize)
                        .is_some_and(|it| it.section == HirStorageSection::SpecialRegister)
            )
        });
    }
    ctx.symtab.insert_symbol(
        ctx.scope,
        sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(item_id),
            qualifiers: qualifiers.to_vec(),
            visibility,
        },
    );
}

/// Appends a newly solved [`HirDataItem`] to `out.items` and registers its symbol in `ctx.symtab`.
///
/// # Arguments
///
/// * `entry` - AST entry.
/// * `scope_link` - `(parent_id, visibility)` pair.
/// * `ty` - Solved [`HirType`].
/// * `placement` - `(aligned_offset, occurs_mult, redef_target)`.
/// * `dims_and_quals` - `(dimensions, qualifiers)` pair.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn record_data_item(
    entry: &DataEntry,
    scope_link: (Option<DataItemId>, GlobalVisibility),
    ty: &HirType,
    placement: (u32, u32, Option<DataItemId>),
    dims_and_quals: (Vec<HirOccursDim>, Vec<SymbolId>),
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> DataItemId {
    let (parent_id, visibility) = scope_link;
    let (aligned_offset, occurs_mult, redef_target) = placement;
    let (dims, qualifiers) = dims_and_quals;
    let next_idx_offset = u32::try_from(out.items.len()).unwrap_or(0);
    let item_id = DataItemId::new(next_idx_offset);
    if let Some(occ) = &entry.occurs {
        let dim_idx = dims.len().saturating_sub(1);
        out.pending_occurs.push((item_id, dim_idx, occ.clone()));
    }
    let item_name = match entry.name {
        DataEntryName::Named(sym) => Some(sym),
        DataEntryName::Filler => None,
    };
    if let Some(sym) = item_name {
        check_and_register_data_symbol(
            sym,
            item_id,
            parent_id,
            &qualifiers,
            visibility,
            entry.span,
            out,
            ctx,
        );
    }
    if let Some(p_item) = parent_id.and_then(|pid| out.items.get_mut(pid.as_u32() as usize)) {
        p_item.children.push(item_id);
    }
    let initial_value = entry
        .value
        .as_ref()
        .and_then(|vc| vc.values.first())
        .and_then(|vr| {
            crate::m17_charset::atom_to_hir_const_m17(&vr.low, ctx.scope, ctx.symtab, ctx.dialect)
        });
    record_table_init_values(entry, item_id, out, ctx);
    let parent_sec = parent_id
        .and_then(|pid| out.items.get(pid.as_u32() as usize))
        .map(|p| p.section);
    let eff_section = resolve_effective_item_section(entry, item_name, parent_sec, ctx);
    if matches!(
        eff_section,
        HirStorageSection::ExternalWorkingStorage { .. }
    ) && entry.value.is_some()
        && entry.level != LevelNumber::Condition88
    {
        let lbl = item_name
            .and_then(|s| ctx.interner.resolve_original(s).ok())
            .unwrap_or("FILLER")
            .to_owned();
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Obsolete,
            Some(entry.span),
            format!("initial VALUE clause ignored for EXTERNAL item '{lbl}'"),
        ));
    }
    if entry.flags.length_mode != coblang_syntax::ast::LengthVariability::Fixed {
        out.dynamic_length_items.insert(item_id);
    }
    out.items.push(HirDataItem {
        id: item_id,
        scope: ctx.scope,
        name: item_name,
        level: entry.level,
        parent: parent_id,
        children: Vec::new(),
        section: eff_section,
        ty: ty.clone(),
        byte_offset: ByteOffset::new(aligned_offset),
        total_byte_size: ty.static_byte_size().saturating_mul(occurs_mult),
        dimensions: dims,
        redefines: redef_target,
        initial_value,
        span: entry.span,
    });
    item_id
}

/// Infers an implicit elementary `PICTURE` from `entry.value` on relaxed/vendor dialects (`syn_value/0013`).
///
/// # Arguments
///
/// * `entry` - Pictureless elementary [`DataEntry`].
/// * `ctx` - Layout context.
fn try_infer_implicit_picture_from_value(
    entry: &DataEntry,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<HirType> {
    let vc = entry.value.as_ref()?;
    let vr = vc.values.first()?;
    let name_lbl = match entry.name {
        DataEntryName::Named(sym) => ctx.interner.resolve_original(sym).unwrap_or("FILLER"),
        DataEntryName::Filler => "FILLER",
    }
    .to_owned();
    let entry_start = SourceSpan::new(
        entry.span.file_id,
        entry.span.start,
        coblang_common::ByteLength::new(1),
        entry.span.expansion_id,
    );
    match &vr.low {
        ValueAtom::String { bytes, .. } => {
            let len = bytes.len().max(1);
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0004Truncate,
                WarningGroup::Obsolete,
                Some(entry_start),
                format!("defining implicit picture size {len} for '{name_lbl}'"),
            ));
            Some(HirType::Alphanumeric {
                byte_len: u32::try_from(len).unwrap_or(1),
                justified: coblang_hir::JustifiedSpec::Left,
            })
        }
        _ => None,
    }
}

/// Checks ISO simple-ODO prohibition on variably-located siblings following an `OCCURS DEPENDING ON` child.
///
/// # Arguments
///
/// * `entry` - Candidate sibling [`DataEntry`].
/// * `parent_frame` - Mutable enclosing group frame, if any.
/// * `ctx` - Layout context.
fn check_odo_variably_located_sibling(
    entry: &DataEntry,
    parent_frame: Option<&mut AncestorFrame>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if let Some(pf) = parent_frame
        && let VariableChildState::SeenVariableChild(odo_span) = pf.variable_child_state
        && entry.redefines.is_none()
        && ctx.dialect.complex_odo == OdoComplexity::SimpleIsoOnly
        && ctx.dialect.odo_slide == coblang_diag::OdoSlidePolicy::FixedMaxOffsets
    {
        pf.variable_child_state = VariableChildState::DiagnosedVariableChild;
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(odo_span),
            String::from(
                "variably-located item after `OCCURS DEPENDING ON` is not permitted in active dialect",
            ),
        ));
    }
}

/// Resolves the effective [`HirStorageSection`] of `entry` (handling `BASED` and `EXTERNAL` flags).
///
/// # Arguments
///
/// * `entry` - Current [`DataEntry`].
/// * `item_name` - Optional item [`SymbolId`].
/// * `parent_sec` - Enclosing parent's storage section, if any.
/// * `ctx` - Layout context.
fn resolve_effective_item_section(
    entry: &DataEntry,
    item_name: Option<SymbolId>,
    parent_sec: Option<HirStorageSection>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirStorageSection {
    let lvl = entry.level.as_u8();
    if entry.flags.residency == ResidencyKind::Based && lvl != 1 && lvl != 77 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("BASED only allowed at 01/77 level"),
        ));
    }
    if entry.flags.residency == ResidencyKind::Based
        || parent_sec == Some(HirStorageSection::BasedStorage)
    {
        HirStorageSection::BasedStorage
    } else if let ExternalLinkage::External(opt_alias) = entry.flags.external {
        if lvl != 1 && lvl != 77 {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                String::from("EXTERNAL only allowed at 01/77 level"),
            ));
        }
        resolve_external_section(opt_alias, item_name, entry.span, ctx)
    } else if let Some(HirStorageSection::ExternalWorkingStorage {
        external_name,
        case_mode,
    }) = parent_sec
    {
        HirStorageSection::ExternalWorkingStorage {
            external_name,
            case_mode,
        }
    } else {
        ctx.section
    }
}

/// Records multi-occurrence table-format `VALUES` constants for `item_id` when more than one literal is declared.
///
/// # Arguments
///
/// * `entry` - Parsed [`DataEntry`].
/// * `item_id` - Allocated [`DataItemId`].
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn record_table_init_values(
    entry: &DataEntry,
    item_id: DataItemId,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if let Some(vc) = entry.value.as_ref()
        && vc.values.len() > 1
    {
        let multi: Vec<HirConstValue> = vc
            .values
            .iter()
            .filter_map(|vr| {
                crate::m17_charset::atom_to_hir_const_m17(
                    &vr.low,
                    ctx.scope,
                    ctx.symtab,
                    ctx.dialect,
                )
            })
            .collect();
        if multi.len() > 1 {
            out.table_init_values.insert(item_id, multi);
        }
    }
}

/// Resolves an `IS EXTERNAL [AS "alias"]` clause into [`HirStorageSection::ExternalWorkingStorage`],
/// diagnosing unnamed `FILLER` entries lacking an `AS` alias.
///
/// # Arguments
///
/// * `opt_alias` - Optional `AS "literal"` symbol.
/// * `item_name` - Declared item identifier (`None` for `FILLER`).
/// * `span` - Declaration span.
/// * `ctx` - Layout context.
fn resolve_external_section(
    opt_alias: Option<SymbolId>,
    item_name: Option<SymbolId>,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirStorageSection {
    if let Some(alias_sym) = opt_alias {
        HirStorageSection::ExternalWorkingStorage {
            external_name: alias_sym,
            case_mode: HirExternalCaseMode::ExactAlias,
        }
    } else if let Some(name_sym) = item_name {
        HirStorageSection::ExternalWorkingStorage {
            external_name: name_sym,
            case_mode: HirExternalCaseMode::CanonicalUpper,
        }
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("EXTERNAL FILLER item requires an explicit AS literal"),
        ));
        ctx.section
    }
}

/// Closes any open group frames on `stack` whose level is `>= target_level`, finalizing group sizes and strides.
///
/// # Arguments
///
/// * `stack` - Open ancestor stack.
/// * `target_level` - Incoming entry level (`1` closes everything).
/// * `items` - Program `HirDataItem` arena.
/// * `ctx` - Layout context receiving group `REDEFINES` diagnostics.
fn close_stack_to_level(
    stack: &mut Vec<AncestorFrame>,
    target_level: u8,
    items: &mut [HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) {
    while let Some(closed) = stack.pop_if(|f| f.level >= target_level) {
        let raw_elem_len = closed
            .cursor_offset
            .saturating_sub(closed.start_offset)
            .max(1);
        let parent_dim_len = stack.last().map_or(0, |p| p.dims.len());
        let closed_idx = closed.item_id.as_u32() as usize;
        let mut group_had_own_occurs = false;
        let mut final_elem_len = raw_elem_len;
        let group_is_variable = closed.variable_child_state.is_variable() || closed.has_own_odo;
        let child_odo_span = match closed.variable_child_state {
            VariableChildState::SeenVariableChild(sp) => Some(sp),
            _ => closed.own_occurs_span,
        };
        let mut redef_check: Option<(Option<DataItemId>, u8, u32, SourceSpan)> = None;
        items.get_mut(closed_idx).into_iter().for_each(|grp_item| {
            let mut mult = 1_u32;
            let elem_len = if grp_item.dimensions.len() > parent_dim_len {
                group_had_own_occurs = true;
                let padded_elem = align_offset_up(raw_elem_len, closed.occurs_sync_align);
                final_elem_len = padded_elem;
                grp_item
                    .dimensions
                    .last_mut()
                    .into_iter()
                    .for_each(|own_dim| {
                        own_dim.element_byte_stride = padded_elem;
                        if own_dim.max != u32::MAX {
                            mult = own_dim.max.max(1);
                        }
                    });
                padded_elem
            } else {
                raw_elem_len
            };
            let total = elem_len.saturating_mul(mult);
            grp_item.ty = HirType::Group {
                static_byte_len: elem_len,
                odo_presence: if group_is_variable {
                    DynamicOdoPresence::HasDynamicOdo
                } else {
                    DynamicOdoPresence::StaticSize
                },
            };
            grp_item.total_byte_size = total;
            if let Some((val_sp, val_len)) = closed.group_value_len_check
                && val_len > total as usize
            {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0004Truncate,
                    WarningGroup::Obsolete,
                    Some(val_sp),
                    format!("`VALUE` literal length ({val_len}) exceeds group size ({total})"),
                ));
            }
            if grp_item.redefines.is_some() {
                redef_check = Some((grp_item.redefines, closed.level, total, grp_item.span));
            }
            if let Some(parent_top) = stack.last_mut() {
                let end_off = closed.start_offset.saturating_add(total);
                if grp_item.redefines.is_none() || end_off > parent_top.cursor_offset {
                    parent_top.cursor_offset = parent_top.cursor_offset.max(end_off);
                }
                if group_is_variable && let Some(odo_sp) = child_odo_span {
                    parent_top.variable_child_state =
                        parent_top.variable_child_state.record_odo(odo_sp);
                }
            }
        });
        validate_closed_group_constraints(
            &closed,
            group_had_own_occurs,
            group_is_variable,
            redef_check,
            items,
            ctx,
        );
        if group_had_own_occurs {
            for desc in items.get_mut(closed_idx + 1..).unwrap_or(&mut []) {
                if let Some(inherited_dim) = desc.dimensions.get_mut(parent_dim_len) {
                    inherited_dim.element_byte_stride = final_elem_len;
                }
            }
        }
    }
}

/// Validates nested `ODO`-in-`OCCURS` and `REDEFINES` size/variable-length rules when closing a group frame.
///
/// # Arguments
///
/// * `closed` - Popped [`AncestorFrame`].
/// * `group_had_own_occurs` - Whether the group itself carried an `OCCURS` clause.
/// * `group_is_variable` - Whether the group or any descendant has dynamic `ODO`.
/// * `redef_check` - Optional `(redef_target, lvl, total_sz, grp_span)` tuple.
/// * `items` - Program `HirDataItem` arena.
/// * `ctx` - Layout context.
fn validate_closed_group_constraints(
    closed: &AncestorFrame,
    group_had_own_occurs: bool,
    group_is_variable: bool,
    redef_check: Option<(Option<DataItemId>, u8, u32, SourceSpan)>,
    items: &[HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let diagnose_parent_occurs = closed.has_own_odo
        || ctx.dialect.odo_slide == coblang_diag::OdoSlidePolicy::FixedMaxOffsets;
    if group_had_own_occurs
        && closed.variable_child_state.is_variable()
        && ctx.dialect.complex_odo == OdoComplexity::SimpleIsoOnly
        && diagnose_parent_occurs
        && let Some(occ_sp) = closed.own_occurs_span
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(occ_sp),
            String::from(
                "group with `OCCURS` clause cannot contain a subordinate `OCCURS DEPENDING ON` item",
            ),
        ));
    }
    if let Some((redef_target, lvl, total_sz, grp_span)) = redef_check {
        if group_is_variable {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(grp_span),
                String::from(
                    "`REDEFINES` group cannot have variable length (`OCCURS DEPENDING ON`)",
                ),
            ));
        }
        check_redefines_size(redef_target, lvl, total_sz, grp_span, items, ctx);
    }
}

/// Returns `true` when `lhs` and `rhs` belong to the same Data Division section (treating `WorkingStorage` and `ExternalWorkingStorage` as siblings).
///
/// # Arguments
///
/// * `lhs` - First storage section.
/// * `rhs` - Second storage section.
fn same_logical_section(lhs: HirStorageSection, rhs: HirStorageSection) -> bool {
    lhs == rhs
        || matches!(
            (lhs, rhs),
            (
                HirStorageSection::WorkingStorage
                    | HirStorageSection::ExternalWorkingStorage { .. },
                HirStorageSection::WorkingStorage
                    | HirStorageSection::ExternalWorkingStorage { .. },
            )
        )
}

/// Validates and resolves `REDEFINES target` to `(Option<DataItemId>, starting_byte_offset)`.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `lvl` - Numeric hierarchy level.
/// * `parent_frame` - Enclosing group frame.
/// * `items` - Solved items slice.
/// * `dynamic_length_items` - Items declared with `ANY LENGTH` / `ANY NUMERIC` / `DYNAMIC LENGTH`.
/// * `ctx` - Layout context.
fn resolve_redefines_and_offset(
    entry: &DataEntry,
    lvl: u8,
    parent_frame: Option<&AncestorFrame>,
    items: &[HirDataItem],
    dynamic_length_items: &BTreeSet<DataItemId>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> (Option<DataItemId>, u32) {
    let default_off = parent_frame.map_or(0, |f| f.cursor_offset);
    let Some(target_sym) = entry.redefines else {
        return (None, default_off);
    };
    if entry.clause_counts.redefines_not_first {
        emit_free_redefines_position_diag(entry.span, ctx);
    }
    if matches!(ctx.section, HirStorageSection::FileSection(_)) && lvl == 1 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`REDEFINES` is not permitted at `01` level in `FILE SECTION`"),
        ));
    }

    let parent_id = parent_frame.map(|f| f.item_id);
    let expected_sec = parent_id
        .and_then(|pid| items.get(pid.as_u32() as usize))
        .map_or(ctx.section, |p| p.section);
    let sibling_opt = items.iter().rev().find(|it| {
        it.parent == parent_id
            && same_logical_section(it.section, expected_sec)
            && it.name == Some(target_sym)
    });

    let Some(target_item) = sibling_opt else {
        let label = ctx
            .interner
            .resolve_original(target_sym)
            .unwrap_or("target");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            format!("`REDEFINES` target `{label}` not found at same level in current group"),
        ));
        return (None, default_off);
    };

    let own_parent_dims = parent_frame.map_or(0, |f| f.dims.len());
    validate_redefines_target_item(
        entry,
        target_item,
        own_parent_dims,
        dynamic_length_items,
        ctx,
    );

    let root_target = target_item.redefines.unwrap_or(target_item.id);
    let start_idx = (target_item.id.as_u32() as usize).saturating_add(1);
    let has_intervention = items.get(start_idx..).unwrap_or(&[]).iter().any(|sib| {
        sib.parent == parent_id
            && same_logical_section(sib.section, expected_sec)
            && sib.level == entry.level
            && sib.redefines != Some(root_target)
    });
    if has_intervention && ctx.dialect.base_dialect != Dialect::MicroFocus {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`REDEFINES` must immediately follow the original definition"),
        ));
    }
    (Some(root_target), target_item.byte_offset.as_u32())
}

/// Validates level, `OCCURS`, `ODO`, `ANY LENGTH`, and direct-chain rules on `target_item` for `REDEFINES`.
///
/// # Arguments
///
/// * `entry` - Redefining [`DataEntry`].
/// * `target_item` - Resolved redefined [`HirDataItem`].
/// * `own_parent_dims` - Enclosing group `OCCURS` depth.
/// * `dynamic_length_items` - Items with `ANY LENGTH` / `DYNAMIC LENGTH`.
/// * `ctx` - Layout context.
fn validate_redefines_target_item(
    entry: &DataEntry,
    target_item: &HirDataItem,
    own_parent_dims: usize,
    dynamic_length_items: &BTreeSet<DataItemId>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if target_item.level != entry.level {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`REDEFINES` item and target must have identical level numbers"),
        ));
    }
    if target_item.dimensions.len() > own_parent_dims {
        if matches!(
            ctx.dialect.base_dialect,
            Dialect::Gnu | Dialect::Default | Dialect::MicroFocus | Dialect::Acu
        ) {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(entry.span),
                String::from("the original definition should not have an `OCCURS` clause"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                String::from("cannot `REDEFINES` an item with an `OCCURS` clause"),
            ));
        }
    }
    let target_has_odo = matches!(
        target_item.ty,
        HirType::Group {
            odo_presence: DynamicOdoPresence::HasDynamicOdo,
            ..
        }
    ) || target_item
        .dimensions
        .last()
        .is_some_and(|d| d.depending_on.is_some());
    if target_has_odo {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from(
                "the original definition cannot have variable occurrence (`OCCURS DEPENDING ON`)",
            ),
        ));
    }
    if dynamic_length_items.contains(&target_item.id) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("the original definition should not have an `ANY LENGTH` clause"),
        ));
    }
    if target_item.redefines.is_some()
        && ctx.dialect.indirect_redefines == RedefinesChainPolicy::DirectOnly
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from(
                "indirect `REDEFINES` of a redefining item is not permitted in active dialect",
            ),
        ));
    }
}

/// Emits a diagnostic for `REDEFINES` placed after `PIC`/`USAGE`/etc. according to `free-redefines-position`.
///
/// # Arguments
///
/// * `span` - Entry span.
/// * `ctx` - Layout context.
fn emit_free_redefines_position_diag(span: SourceSpan, ctx: &mut SectionLayoutCtx<'_>) {
    let default_disp = match ctx.dialect.base_dialect {
        Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023 => {
            coblang_diag::FeatureDisposition::Error
        }
        _ => coblang_diag::FeatureDisposition::Warning,
    };
    let disp = ctx
        .dialect
        .feature_rules
        .get("free-redefines-position")
        .copied()
        .unwrap_or(default_disp);
    match disp {
        coblang_diag::FeatureDisposition::Error
        | coblang_diag::FeatureDisposition::Unconformable => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from("`REDEFINES` clause must immediately follow entry-name"),
            ));
        }
        coblang_diag::FeatureDisposition::Warning
        | coblang_diag::FeatureDisposition::Archaic
        | coblang_diag::FeatureDisposition::Obsolete => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(span),
                String::from("`REDEFINES` clause not following entry-name used"),
            ));
        }
        coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
    }
}

/// Checks redefining item size against the redefined target size.
///
/// # Arguments
///
/// * `redef_target` - Optional target `DataItemId`.
/// * `lvl` - Numeric hierarchy level.
/// * `own_size` - Total size of redefining item.
/// * `span` - Entry span.
/// * `items` - Solved items slice.
/// * `ctx` - Layout context.
fn check_redefines_size(
    redef_target: Option<DataItemId>,
    lvl: u8,
    own_size: u32,
    span: SourceSpan,
    items: &[HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let Some(target) = redef_target.and_then(|tid| items.get(tid.as_u32() as usize)) else {
        return;
    };
    if own_size <= target.total_byte_size {
        return;
    }
    let is_external_01 = matches!(
        target.section,
        HirStorageSection::ExternalWorkingStorage { .. }
    );
    if lvl == 1 && !is_external_01 {
        let grp = if ctx.dialect.base_dialect == Dialect::Cobol85 {
            WarningGroup::Redefinition
        } else {
            WarningGroup::DialectExtension
        };
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0003Redefinition,
            grp,
            Some(span),
            format!(
                "size of `01` redefining item ({own_size}) is larger than redefined item ({})",
                target.total_byte_size
            ),
        ));
        return;
    }
    match ctx.dialect.larger_redefines {
        coblang_diag::FeatureDisposition::Error
        | coblang_diag::FeatureDisposition::Unconformable => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!(
                    "redefining item size ({own_size}) exceeds redefined item size ({})",
                    target.total_byte_size
                ),
            ));
        }
        coblang_diag::FeatureDisposition::Warning
        | coblang_diag::FeatureDisposition::Archaic
        | coblang_diag::FeatureDisposition::Obsolete => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(span),
                format!(
                    "size of redefining item ({own_size}) is larger than redefined item ({})",
                    target.total_byte_size
                ),
            ));
        }
        coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
    }
}

/// Validates `OCCURS` placement (`01`/`77`/`66`/`88`, `0` count, `min > max`, `UNBOUNDED`, nested `ODO`).
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `lvl` - Numeric level.
/// * `is_group` - Whether this entry is a group item.
/// * `parent_frame` - Enclosing group frame.
/// * `ctx` - Layout context.
fn validate_occurs_rules(
    entry: &DataEntry,
    lvl: u8,
    is_group: bool,
    parent_frame: Option<&AncestorFrame>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let Some(occ) = &entry.occurs else {
        return;
    };
    validate_top_level_and_bounds_occurs(entry, occ, lvl, ctx);

    if occ.depending_on.is_some() && !occ.meta.has_to_clause {
        if matches!(
            ctx.dialect.base_dialect,
            Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
        ) && ctx.dialect.explicit_relax_syntax
            == coblang_diag::ExplicitSyntaxRelaxation::DefaultStandard
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(occ.span),
                String::from("`OCCURS DEPENDING ON` without `TO` phrase does not conform"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(occ.span),
                String::from("`OCCURS DEPENDING ON` without `TO` phrase used"),
            ));
        }
    } else if occ.meta.has_to_clause && occ.depending_on.is_none() {
        if ctx.dialect.explicit_relax_syntax
            == coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
        {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(occ.span),
                String::from("`TO` phrase without `DEPENDING` phrase"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(occ.span),
                String::from("`TO` phrase without `DEPENDING` phrase"),
            ));
        }
    }

    if let Some(ibk_sp) = occ.meta.indexed_before_key_span {
        if ctx.dialect.explicit_relax_syntax
            == coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
        {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(ibk_sp),
                String::from("`INDEXED BY` should follow `ASCENDING`/`DESCENDING KEY`"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(ibk_sp),
                String::from("`INDEXED BY` should follow `ASCENDING`/`DESCENDING KEY`"),
            ));
        }
    }

    if occ.depending_on.is_some()
        && parent_frame.is_some_and(|f| f.under_odo)
        && (ctx.dialect.complex_odo == OdoComplexity::SimpleIsoOnly
            || (ctx.dialect.base_dialect == Dialect::Gnu
                && ctx.dialect.odo_slide != coblang_diag::OdoSlidePolicy::SlideVariablyLocated
                && !is_group))
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(occ.span),
            String::from("nested `OCCURS DEPENDING ON` is not permitted in active dialect"),
        ));
    }
}

/// Validates top-level (`01`/`77`) `OCCURS` disposition and numeric/unbounded `OCCURS` bounds.
///
/// # Arguments
///
/// * `entry` - Owning AST [`DataEntry`].
/// * `occ` - Parsed [`OccursClause`].
/// * `lvl` - Numeric level (`1`..=`49` or `77`).
/// * `ctx` - Layout context.
fn validate_top_level_and_bounds_occurs(
    entry: &DataEntry,
    occ: &OccursClause,
    lvl: u8,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if matches!(lvl, 1 | 77) {
        let default_disp = if matches!(
            ctx.dialect.base_dialect,
            Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
        ) {
            coblang_diag::FeatureDisposition::Unconformable
        } else {
            coblang_diag::FeatureDisposition::Ok
        };
        let disp = ctx
            .dialect
            .feature_rules
            .get("top-level-occurs-clause")
            .copied()
            .unwrap_or(default_disp);
        match disp {
            coblang_diag::FeatureDisposition::Error
            | coblang_diag::FeatureDisposition::Unconformable => {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(occ.span),
                    format!(
                        "`OCCURS` clause is not permitted at level `{lvl:02}` in active dialect"
                    ),
                ));
            }
            coblang_diag::FeatureDisposition::Warning
            | coblang_diag::FeatureDisposition::Archaic
            | coblang_diag::FeatureDisposition::Obsolete => {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Obsolete,
                    Some(occ.span),
                    format!("`{lvl:02}` `OCCURS` clause used"),
                ));
            }
            coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
        }
    }

    match occ.max {
        OccursUpperBound::Bounded(max_n) => {
            if max_n == 0 || occ.min > max_n || (occ.meta.has_to_clause && occ.min >= max_n) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(occ.span),
                    format!("invalid `OCCURS` bounds ({} TO {max_n})", occ.min),
                ));
            }
        }
        OccursUpperBound::Unbounded => {
            let entry_start = SourceSpan::new(
                entry.span.file_id,
                entry.span.start,
                coblang_common::ByteLength::new(1),
                entry.span.expansion_id,
            );
            if ctx.section != HirStorageSection::Linkage {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(entry_start),
                    String::from("`OCCURS UNBOUNDED` item must be in `LINKAGE SECTION`"),
                ));
            }
            if occ.depending_on.is_none() {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(occ.span),
                    String::from("`OCCURS UNBOUNDED` requires `DEPENDING ON`"),
                ));
            }
            if matches!(
                ctx.dialect.base_dialect,
                Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014
            ) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0009DialectUnconformable,
                    Some(occ.span),
                    String::from("`OCCURS UNBOUNDED` does not conform to active dialect"),
                ));
            }
        }
    }
}

/// Validates the clauses on a level-`66` entry and extracts `(data_name, renames_clause)`.
///
/// # Arguments
///
/// * `entry` - AST `66` entry.
/// * `sink` - [`DiagnosticSink`] receiving layout diagnostics.
fn validate_renames_header<'a>(
    entry: &'a DataEntry,
    sink: &mut DiagnosticSink,
) -> Option<(SymbolId, &'a coblang_syntax::ast::RenamesRange)> {
    if entry.picture.is_some()
        || entry.usage.is_some()
        || entry.occurs.is_some()
        || entry.value.is_some()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from(
                "level `66 RENAMES` cannot specify `PICTURE`, `USAGE`, `OCCURS`, or `VALUE`",
            ),
        ));
    }
    let DataEntryName::Named(sym) = entry.name else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `66` entry requires a data-name before `RENAMES`"),
        ));
        return None;
    };
    let Some(ren) = &entry.renames else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `66` entry requires a `RENAMES` clause"),
        ));
        return None;
    };
    Some((sym, ren))
}

/// Resolves a `RENAMES` endpoint path (`from` or `thru`), preferring descendants of `anchor` when unqualified.
///
/// # Arguments
///
/// * `path` - Qualified endpoint symbol path.
/// * `anchor` - Optional associated `01`/`77` record anchor.
/// * `is_thru` - `true` for `THRU` endpoint messages, `false` for start endpoint.
/// * `span` - `RENAMES` clause span.
/// * `items` - Solved items slice.
/// * `ctx` - Layout context.
fn resolve_renames_endpoint(
    path: &[SymbolId],
    anchor: Option<DataItemId>,
    is_thru: bool,
    span: SourceSpan,
    items: &[HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<DataItemId> {
    let (&base, quals) = path.split_first()?;
    if quals.is_empty()
        && let Some(anc) = anchor
    {
        let scoped: Vec<DataItemId> = items
            .iter()
            .filter(|it| {
                it.name == Some(base)
                    && it.level != LevelNumber::Renames66
                    && root_anchor_of_item(it.id, items) == anc
            })
            .map(|it| it.id)
            .collect();
        if let [single] = scoped.as_slice() {
            return Some(*single);
        }
    }
    match ctx
        .symtab
        .resolve_symbol(ctx.scope, base, quals, span, ctx.interner, ctx.sink)
    {
        Some(ResolvedSymbol::DataItem(id)) => Some(id),
        Some(ResolvedSymbol::Condition88(_)) => {
            let msg = if is_thru {
                "`RENAMES THRU` may not reference a level `88` condition-name"
            } else {
                "`RENAMES` may not reference a level `88` condition-name"
            };
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from(msg),
            ));
            None
        }
        Some(ResolvedSymbol::Constant(_)) => {
            let lbl = ctx.interner.resolve_original(base).unwrap_or("const");
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("a constant may not be used in `RENAMES` (`{lbl}`)"),
            ));
            None
        }
        _ => None,
    }
}

/// Resolves and validates a level-`66 RENAMES` entry.
///
/// # Arguments
///
/// * `entry` - AST `66` entry.
/// * `root_01` - Enclosing `01` record `DataItemId`.
/// * `renames_anchor` - Preceding `01` or `77` anchor `DataItemId`.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn handle_renames_66(
    entry: &DataEntry,
    root_01: Option<DataItemId>,
    renames_anchor: Option<DataItemId>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let Some((sym, ren)) = validate_renames_header(entry, ctx.sink) else {
        return;
    };
    let Some(from_id) =
        resolve_renames_endpoint(&ren.from, renames_anchor, false, ren.span, &out.items, ctx)
    else {
        return;
    };
    let Some(from_item) = out.items.get(from_id.as_u32() as usize).cloned() else {
        return;
    };
    check_renames_target_level(from_item.level, ren.span, ctx);
    let from_anchor = root_anchor_of_item(from_id, &out.items);
    if Some(from_anchor) != renames_anchor {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("`RENAMES` item must immediately follow its associated record"),
        ));
    }
    if !from_item.dimensions.is_empty() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("cannot use `RENAMES` on or subordinate to an `OCCURS` table"),
        ));
    }

    let start_off = from_item.byte_offset.as_u32();
    let (end_off, end_id) = resolve_renames_thru_end(
        ren,
        from_id,
        from_anchor,
        start_off,
        start_off.saturating_add(from_item.total_byte_size),
        &out.items,
        ctx,
    );
    validate_renames_spanned_items(
        from_id,
        end_id,
        ren.span,
        &out.items,
        &out.pending_occurs,
        ctx.sink,
    );

    let span_len = end_off.saturating_sub(start_off).max(1);
    let renames_ty = if ren.thru.is_none()
        && from_item.dimensions.is_empty()
        && !matches!(from_item.ty, HirType::Group { .. })
    {
        from_item.ty
    } else {
        HirType::Group {
            static_byte_len: span_len,
            odo_presence: DynamicOdoPresence::StaticSize,
        }
    };
    let eff_parent = root_01.or(renames_anchor);
    let item_id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
    out.items.push(HirDataItem {
        id: item_id,
        scope: ctx.scope,
        name: Some(sym),
        level: LevelNumber::Renames66,
        parent: eff_parent,
        children: Vec::new(),
        section: ctx.section,
        ty: renames_ty,
        byte_offset: ByteOffset::new(start_off),
        total_byte_size: span_len,
        dimensions: Vec::new(),
        redefines: None,
        initial_value: None,
        span: entry.span,
    });
    register_renames_symbol(sym, item_id, eff_parent, entry.span, out, ctx);
}

/// Registers a solved level-`66 RENAMES` symbol in `ctx.symtab`, emitting `-Wredefinition` on duplicate sibling names.
///
/// # Arguments
///
/// * `sym` - `RENAMES` item [`SymbolId`].
/// * `item_id` - Allocated [`DataItemId`].
/// * `eff_parent` - Enclosing `01` or `77` anchor [`DataItemId`].
/// * `span` - Entry span.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn register_renames_symbol(
    sym: SymbolId,
    item_id: DataItemId,
    eff_parent: Option<DataItemId>,
    span: SourceSpan,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let qualifiers: Vec<SymbolId> = eff_parent
        .and_then(|rid| out.items.get(rid.as_u32() as usize))
        .and_then(|r| r.name)
        .into_iter()
        .collect();
    if out.items.iter().any(|it| {
        it.id != item_id
            && it.parent == eff_parent
            && same_logical_section(it.section, ctx.section)
            && it.name == Some(sym)
    }) {
        let lbl = ctx.interner.resolve_original(sym).unwrap_or("renames");
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0003Redefinition,
            WarningGroup::Redefinition,
            Some(span),
            format!("redefinition of `{lbl}`"),
        ));
    }
    ctx.symtab.insert_symbol(
        ctx.scope,
        sym,
        SymbolCandidate {
            target: ResolvedSymbol::DataItem(item_id),
            qualifiers,
            visibility: ctx.inherited_global,
        },
    );
}

/// Checks `renames-uncommon-levels` dialect disposition for `01`, `66`, and `77` `RENAMES` targets.
///
/// # Arguments
///
/// * `level` - Target item [`LevelNumber`].
/// * `span` - `RENAMES` clause span.
/// * `ctx` - Layout context.
fn check_renames_target_level(
    level: LevelNumber,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if !matches!(
        level,
        LevelNumber::Hierarchy(1)
            | LevelNumber::Independent77
            | LevelNumber::Renames66
            | LevelNumber::Condition88
    ) {
        return;
    }
    let disp = ctx
        .dialect
        .feature_rules
        .get("renames-uncommon-levels")
        .copied()
        .unwrap_or(coblang_diag::FeatureDisposition::Unconformable);
    match disp {
        coblang_diag::FeatureDisposition::Error
        | coblang_diag::FeatureDisposition::Unconformable => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from("invalid target level (`01`, `66`, or `77`) for `66 RENAMES`"),
            ));
        }
        coblang_diag::FeatureDisposition::Warning
        | coblang_diag::FeatureDisposition::Archaic
        | coblang_diag::FeatureDisposition::Obsolete => {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                String::from("`RENAMES` of `01`, `66`, or `77` level item used"),
            ));
        }
        coblang_diag::FeatureDisposition::Ok | coblang_diag::FeatureDisposition::Ignore => {}
    }
}

/// Walks parent pointers to return the outermost enclosing `01`/`77` [`DataItemId`] of `id`.
///
/// # Arguments
///
/// * `id` - Starting [`DataItemId`].
/// * `items` - Solved items slice.
#[must_use]
fn root_anchor_of_item(id: DataItemId, items: &[HirDataItem]) -> DataItemId {
    let mut cur = id;
    let mut guard = 0_usize;
    while let Some(it) = items.get(cur.as_u32() as usize) {
        let Some(p) = it.parent else {
            return cur;
        };
        cur = p;
        guard += 1;
        if guard > items.len() {
            break;
        }
    }
    cur
}

/// Returns `true` when `candidate` is strictly subordinate to `ancestor` in `items`.
///
/// # Arguments
///
/// * `candidate` - Potential descendant [`DataItemId`].
/// * `ancestor` - Potential ancestor [`DataItemId`].
/// * `items` - Solved items slice.
#[must_use]
fn is_strict_descendant_of(
    candidate: DataItemId,
    ancestor: DataItemId,
    items: &[HirDataItem],
) -> bool {
    let mut cur = items
        .get(candidate.as_u32() as usize)
        .and_then(|it| it.parent);
    let mut guard = 0_usize;
    while let Some(pid) = cur {
        if pid == ancestor {
            return true;
        }
        cur = items.get(pid.as_u32() as usize).and_then(|it| it.parent);
        guard += 1;
        if guard > items.len() {
            break;
        }
    }
    false
}

/// Validates that no item within `[from_id ..= end_id]` (plus descendants of `end_id`) is a pointer/object-ref or ODO table.
///
/// # Arguments
///
/// * `from_id` - `RENAMES` start [`DataItemId`].
/// * `end_id` - `RENAMES` end [`DataItemId`].
/// * `span` - `RENAMES` clause span.
/// * `items` - Solved items slice.
/// * `pending_occurs` - Deferred `OCCURS` clauses awaiting `resolve_odo_targets`.
/// * `sink` - Diagnostic sink.
fn validate_renames_spanned_items(
    from_id: DataItemId,
    end_id: DataItemId,
    span: SourceSpan,
    items: &[HirDataItem],
    pending_occurs: &[(DataItemId, usize, OccursClause)],
    sink: &mut DiagnosticSink,
) {
    let lo = from_id.as_u32() as usize;
    let mut hi = end_id.as_u32() as usize;
    if hi < lo {
        return;
    }
    while let Some(next_id) = items
        .get(hi + 1)
        .map(|it| it.id)
        .filter(|&cid| is_strict_descendant_of(cid, end_id, items))
    {
        hi = next_id.as_u32() as usize;
    }
    let mut reported_ptr = false;
    let mut reported_odo = false;
    for it in items.get(lo..=hi).into_iter().flatten() {
        if !reported_ptr
            && matches!(
                it.ty,
                HirType::Pointer | HirType::ProgramPointer | HirType::ObjectRef { .. }
            )
        {
            reported_ptr = true;
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from("`RENAMES` range may not contain a `POINTER` or `OBJECT REFERENCE`"),
            ));
        }
        let has_odo = it.dimensions.iter().any(|d| d.depending_on.is_some())
            || pending_occurs
                .iter()
                .any(|(tid, _, occ)| *tid == it.id && occ.depending_on.is_some());
        if !reported_odo && has_odo {
            reported_odo = true;
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from("`RENAMES` range may not contain an `OCCURS DEPENDING` table"),
            ));
        }
    }
}

/// Computes the exclusive end byte offset and end item of `66 RENAMES from [THRU thru]`.
///
/// # Arguments
///
/// * `ren` - `RENAMES` AST range.
/// * `from_id` - Start item [`DataItemId`].
/// * `from_anchor` - Root `01`/`77` anchor of `from_id`.
/// * `start_off` - Start byte offset.
/// * `default_end` - End byte offset when `THRU` is omitted.
/// * `items` - Solved items slice.
/// * `ctx` - Layout context.
fn resolve_renames_thru_end(
    ren: &coblang_syntax::ast::RenamesRange,
    from_id: DataItemId,
    from_anchor: DataItemId,
    start_off: u32,
    default_end: u32,
    items: &[HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) -> (u32, DataItemId) {
    let Some(thru_path) = &ren.thru else {
        return (default_end, from_id);
    };
    let Some(thru_id) =
        resolve_renames_endpoint(thru_path, Some(from_anchor), true, ren.span, items, ctx)
    else {
        return (default_end, from_id);
    };
    let Some(thru_item) = items.get(thru_id.as_u32() as usize) else {
        return (default_end, from_id);
    };
    check_renames_target_level(thru_item.level, ren.span, ctx);
    let thru_anchor = root_anchor_of_item(thru_id, items);
    if thru_anchor != from_anchor {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("`RENAMES` start and `THRU` items must belong to the same record"),
        ));
        return (default_end, from_id);
    }
    if !thru_item.dimensions.is_empty() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("`RENAMES THRU` item cannot have or be subordinate to `OCCURS`"),
        ));
    }
    if thru_id == from_id || is_strict_descendant_of(thru_id, from_id, items) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("`THRU` item may not be identical or subordinate to start item"),
        ));
        (default_end, from_id)
    } else if thru_id.as_u32() < from_id.as_u32() || (thru_item.byte_offset.as_u32() < start_off) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(ren.span),
            String::from("`RENAMES ... THRU` end item must follow start item"),
        ));
        (default_end, from_id)
    } else {
        (
            thru_item
                .byte_offset
                .as_u32()
                .saturating_add(thru_item.total_byte_size),
            thru_id,
        )
    }
}

/// Validates and registers a level-`78` or `01 CONSTANT` compile-time constant.
///
/// # Arguments
///
/// * `entry` - AST constant entry.
/// * `ctx` - Layout context.
fn handle_constant_78(entry: &DataEntry, ctx: &mut SectionLayoutCtx<'_>) {
    if entry.level == LevelNumber::Constant78 {
        let default_disp = if matches!(
            ctx.dialect.base_dialect,
            Dialect::Cobol2002 | Dialect::Cobol2014
        ) {
            coblang_diag::FeatureDisposition::Unconformable
        } else {
            coblang_diag::FeatureDisposition::Ok
        };
        let disp = ctx
            .dialect
            .feature_rules
            .get("constant-78")
            .copied()
            .unwrap_or(default_disp);
        if matches!(
            disp,
            coblang_diag::FeatureDisposition::Error
                | coblang_diag::FeatureDisposition::Unconformable
        ) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                String::from("level `78 VALUE` constant is not permitted in active dialect"),
            ));
        }
    }
    if entry.picture.is_some() || entry.occurs.is_some() || entry.redefines.is_some() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("compile-time constant cannot have `PICTURE`, `OCCURS`, or `REDEFINES`"),
        ));
    }
    let DataEntryName::Named(sym) = entry.name else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("constant entry requires an identifier"),
        ));
        return;
    };
    let Some(vc) = &entry.value else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("constant entry requires a `VALUE` / `AS` literal"),
        ));
        return;
    };
    if let Some(first) = vc.values.first()
        && let Some(cval) = crate::m17_charset::atom_to_hir_const_m17(
            &first.low,
            ctx.scope,
            ctx.symtab,
            ctx.dialect,
        )
    {
        if entry.level == LevelNumber::Constant78 && entry.flags.global == GlobalVisibility::Global
        {
            ctx.symtab.insert_group_global_constant(sym, cval.clone());
        }
        ctx.symtab.insert_symbol(
            ctx.scope,
            sym,
            SymbolCandidate {
                target: ResolvedSymbol::Constant(cval),
                qualifiers: Vec::new(),
                visibility: entry.flags.global,
            },
        );
    }
}

/// Validates and registers a level-`88` condition-name entry.
///
/// # Arguments
///
/// * `entry` - AST `88` entry.
/// * `parent_cond_item` - Owning conditional variable `(DataItemId, GlobalVisibility)`.
/// * `stack` - Ancestor group stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn handle_condition_88(
    entry: &DataEntry,
    parent_cond_item: Option<(DataItemId, GlobalVisibility)>,
    stack: &[AncestorFrame],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if entry.picture.is_some()
        || entry.usage.is_some()
        || entry.occurs.is_some()
        || entry.redefines.is_some()
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `88` condition-name cannot have `PICTURE`, `USAGE`, `OCCURS`, or `REDEFINES`"),
        ));
    }
    let Some((parent_id, parent_vis, parent_ty)) = parent_cond_item.and_then(|(pid, pvis)| {
        out.items
            .get(pid.as_u32() as usize)
            .map(|it| (pid, pvis, it.ty.clone()))
    }) else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `88` condition-name has no preceding conditional variable"),
        ));
        return;
    };
    let val_role = entry.flags.validation.as_ref().and_then(|v| v.cond88_role);
    let sym = match entry.name {
        DataEntryName::Named(s) => Some(s),
        DataEntryName::Filler if val_role.is_some() => None,
        DataEntryName::Filler => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                String::from("level `88` entry requires a condition-name"),
            ));
            return;
        }
    };
    let Some(vc) = &entry.value else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `88` condition-name requires a `VALUE` clause"),
        ));
        return;
    };

    let parent_lbl = out
        .items
        .get(parent_id.as_u32() as usize)
        .and_then(|it| it.name)
        .and_then(|s| ctx.interner.resolve_original(s).ok())
        .unwrap_or("item")
        .to_owned();
    let mut ranges = Vec::new();
    for vr in &vc.values {
        check_atom_domain(&vr.low, &parent_ty, vr.span, ctx);
        if vr.high.is_none() {
            check_cond88_atom_constant_size(&vr.low, &parent_ty, &parent_lbl, entry.span, ctx);
        }
        if let Some(hi) = &vr.high {
            check_atom_domain(hi, &parent_ty, vr.span, ctx);
            check_range_ordering(&vr.low, hi, vr.span, ctx);
        }
        if let Some(lo_c) =
            crate::m17_charset::atom_to_hir_const_m17(&vr.low, ctx.scope, ctx.symtab, ctx.dialect)
        {
            let hi_c = vr.high.as_ref().and_then(|h| {
                crate::m17_charset::atom_to_hir_const_m17(h, ctx.scope, ctx.symtab, ctx.dialect)
            });
            ranges.push((lo_c, hi_c));
        }
    }

    let false_value = vc.false_value.as_ref().and_then(|fv| {
        crate::m17_charset::atom_to_hir_const_m17(fv, ctx.scope, ctx.symtab, ctx.dialect)
    });
    let idx = out.conditions_88.len();
    let c88_sym = sym.unwrap_or_else(|| {
        ctx.interner
            .intern(&format!("__COBLANG_VAL88_{idx}"))
            .unwrap_or(SymbolId::new(0))
    });
    out.conditions_88.push(HirCondition88 {
        name: c88_sym,
        parent_item: parent_id,
        ranges,
        false_value,
        span: entry.span,
    });
    register_condition_88_entry(
        sym,
        val_role,
        idx,
        (parent_id, parent_vis, entry.span),
        stack,
        out,
        ctx,
    );
}

/// Emits `-Wconstant-expression` warnings when a scalar level-`88` value literal cannot equal `parent_ty`.
///
/// # Arguments
///
/// * `atom` - Level-`88` [`ValueAtom`].
/// * `parent_ty` - Conditional variable [`HirType`].
/// * `parent_lbl` - Conditional variable source name.
/// * `span` - Level-`88` entry span.
/// * `ctx` - Layout context.
fn check_cond88_atom_constant_size(
    atom: &ValueAtom,
    parent_ty: &HirType,
    parent_lbl: &str,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match (atom, parent_ty) {
        (
            ValueAtom::Integer(num_sym),
            HirType::ZonedDecimal { digits, scale, .. }
            | HirType::PackedDecimal { digits, scale, .. }
            | HirType::BinaryInt { digits, scale, .. },
        ) => {
            let raw = ctx.interner.resolve_original(*num_sym).unwrap_or("");
            if !raw.starts_with('-') {
                let sig_int = raw.trim_start_matches('+').trim_start_matches('0').len();
                let max_int = usize::from(digits.get())
                    .saturating_sub(usize::try_from(scale.get().max(0)).unwrap_or(0));
                if sig_int > max_int {
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::StrictTyping,
                        Some(span),
                        format!("literal `{raw}` has more digits than `{parent_lbl}`"),
                    ));
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::StrictTyping,
                        Some(span),
                        String::from("expression is always FALSE"),
                    ));
                }
            }
        }
        (
            ValueAtom::Decimal {
                digits: d_sym,
                scale: lit_scale,
                sign,
            },
            HirType::ZonedDecimal { digits, scale, .. }
            | HirType::PackedDecimal { digits, scale, .. }
            | HirType::BinaryInt { digits, scale, .. },
        ) => {
            if *sign != coblang_syntax::LiteralSign::Negative {
                let d_txt = ctx.interner.resolve_original(*d_sym).unwrap_or("");
                let ls = usize::try_from(lit_scale.get().max(0)).unwrap_or(0);
                let int_len = d_txt.len().saturating_sub(ls);
                let sig_int = d_txt
                    .get(..int_len)
                    .unwrap_or("")
                    .trim_start_matches('0')
                    .len();
                let max_int = usize::from(digits.get())
                    .saturating_sub(usize::try_from(scale.get().max(0)).unwrap_or(0));
                if sig_int > max_int {
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::StrictTyping,
                        Some(span),
                        format!("literal has more digits than `{parent_lbl}`"),
                    ));
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::StrictTyping,
                        Some(span),
                        String::from("expression is always FALSE"),
                    ));
                }
            }
        }
        (
            ValueAtom::String { bytes, .. },
            HirType::Alphanumeric { byte_len, .. } | HirType::Alphabetic { byte_len, .. },
        ) => {
            let max_len = *byte_len as usize;
            if bytes.len() > max_len
                && bytes
                    .get(max_len..)
                    .is_some_and(|tail| tail.iter().any(|&b| b != b' '))
            {
                let lit_preview = String::from_utf8_lossy(bytes);
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::StrictTyping,
                    Some(span),
                    format!("literal `{lit_preview}` is longer than `{parent_lbl}`"),
                ));
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::StrictTyping,
                    Some(span),
                    String::from("expression is always FALSE"),
                ));
            }
        }
        _ => {}
    }
}

/// Records optional `VALIDATE` `88` role metadata and inserts a named level-`88` symbol into `ctx.symtab`.
///
/// # Arguments
///
/// * `sym` - Optional condition-88 identifier (`None` for unnamed `88 VALID`/`INVALID` entries).
/// * `val_role` - Optional `VALIDATE` `88` role (`Valid` vs `Invalid`).
/// * `idx` - Index in `out.conditions_88`.
/// * `parent` - Owning conditional variable `(DataItemId, GlobalVisibility, SourceSpan)`.
/// * `stack` - Ancestor group stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn register_condition_88_entry(
    sym: Option<SymbolId>,
    val_role: Option<coblang_syntax::ast::Validate88Role>,
    idx: usize,
    parent: (DataItemId, GlobalVisibility, SourceSpan),
    stack: &[AncestorFrame],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (parent_id, parent_vis, cond_span) = parent;
    match val_role {
        Some(coblang_syntax::ast::Validate88Role::Valid) => {
            out.validation_rules
                .entry(parent_id)
                .or_default()
                .valid_88_indices
                .push(idx);
        }
        Some(coblang_syntax::ast::Validate88Role::Invalid) => {
            out.validation_rules
                .entry(parent_id)
                .or_default()
                .invalid_88_indices
                .push(idx);
        }
        None => {}
    }

    let Some(sym) = sym else {
        return;
    };
    let mut quals = build_qualifiers(stack, ctx.file_qual);
    if let Some(p_name) = out
        .items
        .get(parent_id.as_u32() as usize)
        .and_then(|it| it.name)
        && quals.first() != Some(&p_name)
    {
        quals.insert(0, p_name);
    }
    let dup_88 = out
        .conditions_88
        .get(..idx)
        .into_iter()
        .flatten()
        .any(|c| c.parent_item == parent_id && c.name == sym)
        || quals.contains(&sym);
    if dup_88 {
        let lbl = ctx.interner.resolve_original(sym).unwrap_or("condition");
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0003Redefinition,
            WarningGroup::Redefinition,
            Some(cond_span),
            format!("redefinition of `{lbl}`"),
        ));
    }
    ctx.symtab.insert_symbol(
        ctx.scope,
        sym,
        SymbolCandidate {
            target: ResolvedSymbol::Condition88(idx),
            qualifiers: quals,
            visibility: parent_vis,
        },
    );
}

/// Validates a non-`88` `VALUE` clause against item residency, `REDEFINES`, `ODO`, `OCCURS`, and `HirType`.
///
/// # Arguments
///
/// * `entry_and_vc` - `(entry, vc)` pair.
/// * `ty_and_dims` - `(ty, dims)` pair.
/// * `is_group` - Whether item is a group.
/// * `under_redef` - Whether item is under `REDEFINES`.
/// * `under_odo` - Whether item is under `OCCURS DEPENDING ON`.
/// * `ctx` - Layout context.
fn validate_value_clause(
    entry_and_vc: (&DataEntry, &ValueClause),
    ty_and_dims: (&HirType, &[HirOccursDim]),
    is_group: bool,
    under_redef: bool,
    under_odo: bool,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (entry, vc) = entry_and_vc;
    let (ty, dims) = ty_and_dims;
    if matches!(ctx.section, HirStorageSection::FileSection(_))
        && matches!(ctx.dialect.base_dialect, Dialect::Cobol85)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(vc.span),
            String::from("`VALUE` clause is not permitted in `FILE SECTION` in COBOL-85"),
        ));
    }
    if under_redef
        && !(matches!(entry.name, DataEntryName::Filler)
            && ctx.dialect.base_dialect == Dialect::Cobol2023)
        && ctx.dialect.base_dialect != Dialect::MicroFocus
        && ctx.dialect.feature_rules.get("redefines-with-value")
            != Some(&coblang_diag::FeatureDisposition::Ok)
    {
        if matches!(
            ctx.dialect.base_dialect,
            Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014
        ) && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(vc.span),
                String::from("`VALUE` clause is not permitted on or under a `REDEFINES` item"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(vc.span),
                String::from("initial `VALUE` clause ignored for `REDEFINES` item"),
            ));
        }
    }
    if under_odo
        && matches!(
            ctx.dialect.base_dialect,
            Dialect::Cobol85 | Dialect::Cobol2014
        )
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(vc.span),
            String::from("`VALUE` clause is not permitted with `OCCURS DEPENDING ON`"),
        ));
    }

    validate_value_arity_against_dims(entry, vc, dims, is_group, ctx);

    if is_group {
        for vr in &vc.values {
            if matches!(
                vr.low,
                ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_)
            ) {
                emit_value_type_warning_or_error(
                    vr.span,
                    String::from("alphanumeric value is expected for group item"),
                    ctx,
                );
            }
        }
    } else {
        for vr in &vc.values {
            if vr.high.is_some() {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(vr.span),
                    String::from(
                        "`VALUE ... THRU` range is only valid on level `88` condition-names",
                    ),
                ));
            }
            check_atom_domain(&vr.low, ty, vr.span, ctx);
        }
    }
}

/// Validates `VALUE` / `VALUES ARE` element counts against `OCCURS` table dimensions.
///
/// # Arguments
///
/// * `entry` - Owning AST [`DataEntry`].
/// * `vc` - Parsed [`ValueClause`].
/// * `dims` - Effective [`HirOccursDim`] slice.
/// * `is_group` - Whether `entry` is a group item.
/// * `ctx` - Layout context.
fn validate_value_arity_against_dims(
    entry: &DataEntry,
    vc: &ValueClause,
    dims: &[HirOccursDim],
    is_group: bool,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if dims.is_empty() {
        if vc.values.len() > 1 {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(vc.span),
                String::from("unexpected `VALUES ARE` multiple values for non-table item"),
            ));
        } else if entry.clause_counts.value_form
            == coblang_syntax::ast::ValueKeywordForm::PluralValues
        {
            if ctx.dialect.explicit_relax_syntax
                == coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
            {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Obsolete,
                    Some(vc.span),
                    String::from("unexpected `VALUES ARE` on non-table item"),
                ));
            } else if ctx.dialect.base_dialect != Dialect::Default {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(vc.span),
                    String::from("unexpected `VALUES ARE` on non-table item"),
                ));
            }
        }
    } else if !is_group {
        let max_elems = dims.iter().fold(1_u64, |acc, d| {
            acc.saturating_mul(u64::from(if d.max == u32::MAX { 1 } else { d.max.max(1) }))
        });
        if vc.values.len() as u64 > max_elems {
            let entry_start = SourceSpan::new(
                entry.span.file_id,
                entry.span.start,
                coblang_common::ByteLength::new(1),
                entry.span.expansion_id,
            );
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry_start),
                format!(
                    "elements in `VALUE` clause ({}) exceed max table occurrences ({max_elems})",
                    vc.values.len()
                ),
            ));
        }
    }
}

/// Emits a `WarningGroup::Truncate` warning when `relaxed_syntax == Relaxed` and an error under `Strict`.
///
/// # Arguments
///
/// * `span` - Value span.
/// * `message` - Diagnostic message.
/// * `ctx` - Layout context.
fn emit_value_type_warning_or_error(
    span: SourceSpan,
    message: String,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0004Truncate,
            WarningGroup::Obsolete,
            Some(span),
            message,
        ));
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            message,
        ));
    }
}

/// Checks compatibility of a `ValueAtom` with `ty` (numeric vs string, sign, precision, length).
///
/// # Arguments
///
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Target [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
fn check_atom_domain(
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if let ValueAtom::Identifier(sym) = atom
        && crate::m17_charset::atom_to_hir_const_m17(atom, ctx.scope, ctx.symtab, ctx.dialect)
            .is_none()
    {
        let lbl = ctx.interner.resolve_original(*sym).unwrap_or("<ident>");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(span),
            format!("syntax error, unexpected Identifier `{lbl}`"),
        ));
        return;
    }
    let cat = if matches!(
        ty,
        HirType::ZonedDecimal {
            blank_zero: BlankZeroSpec::BlankWhenZero,
            ..
        }
    ) {
        DataCategory::NumericEdited
    } else {
        ty.category()
    };
    match cat {
        DataCategory::Numeric => check_numeric_atom_domain(atom, ty, span, ctx),
        DataCategory::Alphabetic
        | DataCategory::Alphanumeric
        | DataCategory::AlphanumericEdited => check_alpha_atom_domain(cat, atom, ty, span, ctx),
        DataCategory::National => check_national_atom_domain(atom, ty, span, ctx),
        DataCategory::NumericEdited => check_numeric_edited_atom_domain(atom, ty, span, ctx),
        _ => {}
    }
}

/// Validates a `VALUE` atom assigned to a [`DataCategory::Numeric`] item.
///
/// # Arguments
///
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Target numeric [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
fn check_numeric_atom_domain(
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match atom {
        ValueAtom::String { .. } => {
            emit_value_type_warning_or_error(
                span,
                String::from("non-numeric literal in `VALUE` clause of numeric data item"),
                ctx,
            );
        }
        ValueAtom::Figurative(fig) => {
            if !matches!(fig, FigurativeValue::Zero) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from(
                        "invalid figurative constant for numeric data item (only `ZERO` allowed)",
                    ),
                ));
            }
        }
        ValueAtom::Integer(sym) => {
            let text = ctx
                .interner
                .resolve_original(*sym)
                .unwrap_or("0")
                .to_owned();
            if text.starts_with(['+', '-']) && is_unsigned_numeric(ty) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("signed `VALUE` literal on unsigned numeric data item"),
                ));
            }
            check_numeric_value_fit(text.trim_start_matches(['+', '-']), 0, ty, span, ctx);
        }
        ValueAtom::Decimal {
            digits,
            scale,
            sign,
        } => {
            if *sign != coblang_syntax::LiteralSign::Unsigned && is_unsigned_numeric(ty) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("signed `VALUE` literal on unsigned numeric data item"),
                ));
            }
            let d_str = ctx
                .interner
                .resolve_original(*digits)
                .unwrap_or("0")
                .to_owned();
            check_numeric_value_fit(&d_str, scale.get(), ty, span, ctx);
        }
        _ => {}
    }
}

/// Validates a `VALUE` atom assigned to an alphabetic or alphanumeric item.
///
/// # Arguments
///
/// * `cat` - Target [`DataCategory`].
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Target [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
fn check_alpha_atom_domain(
    cat: DataCategory,
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match atom {
        ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_) => {
            emit_value_type_warning_or_error(
                span,
                String::from(
                    "numeric literal is not permitted in `VALUE` of alphanumeric/alphabetic item",
                ),
                ctx,
            );
        }
        ValueAtom::Figurative(fig) => {
            if cat == DataCategory::Alphabetic
                && !matches!(fig, FigurativeValue::Space | FigurativeValue::All(_))
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("invalid figurative constant in `VALUE` of alphabetic item"),
                ));
            }
        }
        ValueAtom::String { bytes, .. } => {
            if cat == DataCategory::Alphabetic
                && !bytes.iter().all(|b| b.is_ascii_alphabetic() || *b == b' ')
            {
                emit_value_type_warning_or_error(
                    span,
                    String::from("`PIC A` alphabetic `VALUE` may only contain letters and spaces"),
                    ctx,
                );
            }
            let cap = ty.static_byte_size() as usize;
            if bytes.len() > cap {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0004Truncate,
                    WarningGroup::Obsolete,
                    Some(span),
                    format!(
                        "`VALUE` literal length ({}) exceeds item size ({cap})",
                        bytes.len()
                    ),
                ));
            }
        }
        ValueAtom::Identifier(_) => {}
    }
}

/// Validates a `VALUE` atom assigned to a [`DataCategory::National`] (`PIC N`) item.
///
/// # Arguments
///
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Target national [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
fn check_national_atom_domain(
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match atom {
        ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_) => {
            emit_value_type_warning_or_error(span, String::from("national value is expected"), ctx);
        }
        ValueAtom::String { bytes, prefix } => {
            let cap_bytes = ty.static_byte_size() as usize;
            if matches!(
                prefix,
                coblang_syntax::StringPrefix::NationalN
                    | coblang_syntax::StringPrefix::NationalHexNX
            ) {
                if bytes.len() > cap_bytes {
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0004Truncate,
                        WarningGroup::Obsolete,
                        Some(span),
                        format!(
                            "`VALUE` size ({}) exceeds national item size ({cap_bytes})",
                            bytes.len()
                        ),
                    ));
                }
            } else {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0004Truncate,
                    WarningGroup::Obsolete,
                    Some(span),
                    String::from("alphanumeric literal used for national item"),
                ));
            }
        }
        _ => {}
    }
}

/// Validates a `VALUE` atom assigned to a [`DataCategory::NumericEdited`] item (`syn_value/0011`).
///
/// # Arguments
///
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Target numeric-edited [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
fn check_numeric_edited_atom_domain(
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match atom {
        ValueAtom::String { bytes, .. } => {
            let cap = ty.static_byte_size() as usize;
            if bytes.len() > cap {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0004Truncate,
                    WarningGroup::Obsolete,
                    Some(span),
                    format!(
                        "`VALUE` literal length ({}) exceeds item size ({cap})",
                        bytes.len()
                    ),
                ));
            }
        }
        ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_) => {
            if matches!(ctx.dialect.base_dialect, Dialect::Cobol85 | Dialect::Ibm) {
                if ctx.dialect.explicit_relax_syntax
                    == coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
                {
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::Obsolete,
                        Some(span),
                        String::from("numeric literal in `VALUE` of numeric-edited item"),
                    ));
                } else {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0009DialectUnconformable,
                        Some(span),
                        String::from(
                            "numeric literal in `VALUE` of numeric-edited item does not conform",
                        ),
                    ));
                }
            }
        }
        _ => {}
    }
}

/// Checks whether non-zero digits of a numeric `VALUE` fit inside `ty` (including `P` scaling).
///
/// # Arguments
///
/// * `all_digits` - Unscaled digit string.
/// * `lit_scale` - Literal scale factor.
/// * `ty` - Target [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
fn check_numeric_value_fit(
    all_digits: &str,
    lit_scale: i16,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (cap_digits, cap_scale) = match ty {
        HirType::ZonedDecimal { digits, scale, .. }
        | HirType::PackedDecimal { digits, scale, .. } => (i16::from(digits.get()), scale.get()),
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            trunc,
            ..
        } => {
            let eff_digits = match trunc {
                TruncationPolicy::TruncateToPic => digits.get(),
                TruncationPolicy::FullBinaryRange | TruncationPolicy::BinaryNoTrunc => {
                    match *byte_width {
                        1 => 3,
                        2 => 5,
                        3 => 8,
                        4 => 10,
                        5..=7 => 18,
                        8 => 20,
                        _ => 38,
                    }
                }
            };
            (i16::from(eff_digits), scale.get())
        }
        _ => return,
    };

    let min_exp = -i32::from(cap_scale);
    let max_exp = i32::from(cap_digits) - 1 - i32::from(cap_scale);
    let total_len = i32::try_from(all_digits.len()).unwrap_or(0);
    let outside_window = all_digits.bytes().enumerate().any(|(idx, b)| {
        if b == b'0' || !b.is_ascii_digit() {
            return false;
        }
        let idx_i32 = i32::try_from(idx).unwrap_or(0);
        let exp = (total_len - 1 - idx_i32) - i32::from(lit_scale);
        exp < min_exp || exp > max_exp
    });

    if outside_window {
        emit_value_type_warning_or_error(
            span,
            String::from(
                "numeric `VALUE` literal exceeds `PICTURE` integer or fractional capacity",
            ),
            ctx,
        );
    }
}

/// Checks `low <= high` on `88` `VALUE low THRU high` ranges.
///
/// # Arguments
///
/// * `low` - Lower bound atom.
/// * `high` - Upper bound atom.
/// * `span` - Range span.
/// * `ctx` - Layout context.
fn check_range_ordering(
    low: &ValueAtom,
    high: &ValueAtom,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match (low, high) {
        (ValueAtom::Integer(lo_s), ValueAtom::Integer(hi_s)) => {
            if let (Ok(l), Ok(h)) = (
                ctx.interner
                    .resolve_original(*lo_s)
                    .unwrap_or("0")
                    .parse::<i128>(),
                ctx.interner
                    .resolve_original(*hi_s)
                    .unwrap_or("0")
                    .parse::<i128>(),
            ) && l > h
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    format!("`THRU` range lower bound ({l}) exceeds upper bound ({h})"),
                ));
            }
        }
        (ValueAtom::String { bytes: lb, .. }, ValueAtom::String { bytes: hb, .. }) if lb > hb => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("`THRU` string range lower bound exceeds upper bound"),
            ));
        }
        _ => {}
    }
}

/// Resolves `OCCURS ... DEPENDING ON` objects and `ASCENDING`/`DESCENDING KEY`s after all items are registered.
///
/// # Arguments
///
/// * `_data` - AST data division (unused; `out.pending_occurs` carries exact `(item_id, dim_idx)` pairs).
/// * `scope` - Owning scope.
/// * `out` - Output [`SolvedDataLayout`].
/// * `dialect` - Active dialect config.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn resolve_odo_targets(
    _data: &DataDivision,
    scope: ScopeId,
    out: &mut SolvedDataLayout,
    dialect: &DialectConfig,
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let pending = core::mem::take(&mut out.pending_occurs);
    for (table_id, dim_idx, occ) in pending {
        if occ.max == OccursUpperBound::Unbounded {
            let mut cur_opt = Some(table_id);
            while let Some(cid) = cur_opt {
                out.dynamic_length_items.insert(cid);
                cur_opt = out
                    .items
                    .get(cid.as_u32() as usize)
                    .and_then(|it| it.parent);
            }
        }
        let dep_sp = occ.meta.depending_on_span.unwrap_or(occ.span);
        if let Some(path) = &occ.depending_on
            && let Some((&base, quals)) = path.split_first()
            && let Some(ResolvedSymbol::DataItem(odo_id)) =
                symtab.resolve_symbol(scope, base, quals, dep_sp, interner, sink)
        {
            let is_int = out
                .items
                .get(odo_id.as_u32() as usize)
                .is_some_and(|odo_item| match &odo_item.ty {
                    HirType::ZonedDecimal { scale, .. }
                    | HirType::PackedDecimal { scale, .. }
                    | HirType::BinaryInt { scale, .. } => scale.get() == 0,
                    _ => false,
                });
            if !is_int {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(dep_sp),
                    String::from("`DEPENDING ON` object must be an elementary integer data item"),
                ));
            }
            let is_table_odo = out
                .items
                .get(odo_id.as_u32() as usize)
                .is_some_and(|odo_item| !odo_item.dimensions.is_empty());
            if is_table_odo && dialect.complex_odo == OdoComplexity::SimpleIsoOnly {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(dep_sp),
                    String::from("`DEPENDING ON` object cannot itself be subscripted/table-bound"),
                ));
            }
            if dialect.odo_slide == coblang_diag::OdoSlidePolicy::SlideVariablyLocated
                && is_item_variably_located(odo_id, &out.items)
                && let Some(odo_item) = out.items.get(odo_id.as_u32() as usize)
            {
                let lbl = interner.resolve_original(base).unwrap_or("ODO object");
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    Some(odo_item.span),
                    format!("`{lbl}` does not have a fixed location"),
                ));
            }
            propagate_depending_on(&mut out.items, table_id, dim_idx, odo_id);
        }

        if !occ.keys.is_empty() {
            let resolved_keys = resolve_occurs_key_list(
                &out.items,
                table_id,
                &occ.keys,
                &occ.meta.key_spans,
                occ.span,
                interner,
                sink,
            );
            let _ = out
                .items
                .get_mut(table_id.as_u32() as usize)
                .and_then(|it| it.dimensions.get_mut(dim_idx))
                .map(|dim| dim.keys = resolved_keys);
        }
    }
}

/// Stamps `depending_on = Some(odo_id)` onto `table_id` and all subordinate descendants at `dim_idx`.
///
/// # Arguments
///
/// * `items` - Program data items slice.
/// * `table_id` - Root table item handle.
/// * `dim_idx` - Dimension index on `table_id`.
/// * `odo_id` - Resolved `DEPENDING ON` object handle.
fn propagate_depending_on(
    items: &mut [HirDataItem],
    table_id: DataItemId,
    dim_idx: usize,
    odo_id: DataItemId,
) {
    let mut work = vec![table_id];
    while let Some(cur_id) = work.pop() {
        let children = items
            .get_mut(cur_id.as_u32() as usize)
            .map_or_default(|item| {
                let _ = item
                    .dimensions
                    .get_mut(dim_idx)
                    .map(|d| d.depending_on = Some(odo_id));
                item.children.clone()
            });
        work.extend_from_slice(&children);
    }
}

/// Returns `true` when `item_id` follows an earlier `OCCURS DEPENDING ON` sibling inside the same `01` record.
///
/// # Arguments
///
/// * `item_id` - Candidate [`DataItemId`].
/// * `items` - Solved [`HirDataItem`] arena.
#[must_use]
fn is_item_variably_located(item_id: DataItemId, items: &[HirDataItem]) -> bool {
    let mut root_id = item_id;
    let mut ancestors = BTreeSet::new();
    let mut cur = items
        .get(item_id.as_u32() as usize)
        .and_then(|it| it.parent);
    while let Some(pid) = cur {
        let _ = ancestors.insert(pid);
        root_id = pid;
        cur = items.get(pid.as_u32() as usize).and_then(|it| it.parent);
    }
    if root_id == item_id {
        return false;
    }
    let start = (root_id.as_u32() as usize).saturating_add(1);
    let end = item_id.as_u32() as usize;
    for cand in items.get(start..end).unwrap_or(&[]) {
        if !ancestors.contains(&cand.id)
            && cand.redefines.is_none()
            && is_strict_descendant_of(cand.id, root_id, items)
            && cand.dimensions.iter().any(|d| d.depending_on.is_some())
        {
            return true;
        }
    }
    false
}

/// Resolves `OCCURS` `ASCENDING`/`DESCENDING KEY` symbol paths within `table_id`'s subtree.
///
/// # Arguments
///
/// * `items` - Program data items slice.
/// * `table_id` - Owning table item handle.
/// * `specs` - AST key specifications on `OCCURS`.
/// * `key_spans` - Per-spec key-path start spans.
/// * `fallback_span` - `OCCURS` clause span fallback.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink for unresolved table keys.
fn resolve_occurs_key_list(
    items: &[HirDataItem],
    table_id: DataItemId,
    specs: &[coblang_syntax::ast::OccursKeySpec],
    key_spans: &[Vec<SourceSpan>],
    fallback_span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Vec<HirTableKey> {
    let mut subtree = Vec::new();
    let mut work = vec![table_id];
    while let Some(cid) = work.pop() {
        subtree.push(cid);
        let children = items
            .get(cid.as_u32() as usize)
            .map_or(&[][..], |it| it.children.as_slice());
        for &ch in children.iter().rev() {
            work.push(ch);
        }
    }
    let mut out_keys = Vec::new();
    for (spec_idx, spec) in specs.iter().enumerate() {
        let direction = match spec.order {
            KeyOrder::Ascending => HirSortDirection::Ascending,
            KeyOrder::Descending => HirSortDirection::Descending,
        };
        let sp_list = key_spans.get(spec_idx).map_or(&[][..], Vec::as_slice);
        for (path_idx, path) in spec.keys.iter().enumerate() {
            let key_sp = sp_list.get(path_idx).copied().unwrap_or(fallback_span);
            let Some((&leaf_sym, quals)) = path.split_first() else {
                continue;
            };
            if let Some(&matched_id) = subtree.iter().find(|&&id| {
                items
                    .get(id.as_u32() as usize)
                    .is_some_and(|it| it.name == Some(leaf_sym))
                    && item_matches_qualifiers(items, id, quals)
            }) {
                let table_dims = items
                    .get(table_id.as_u32() as usize)
                    .map_or(0, |it| it.dimensions.len());
                let key_dims = items
                    .get(matched_id.as_u32() as usize)
                    .map_or(0, |it| it.dimensions.len());
                if key_dims > table_dims {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(key_sp),
                        String::from("a subscripted data-item cannot be used here"),
                    ));
                } else {
                    out_keys.push(HirTableKey {
                        direction,
                        key_item: matched_id,
                    });
                }
            } else {
                let lbl = interner.resolve_original(leaf_sym).unwrap_or("key");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(key_sp),
                    format!("`OCCURS KEY` `{lbl}` is not defined within table entry"),
                ));
            }
        }
    }
    out_keys
}

/// Checks whether `quals` appear in order along `item_id`'s parent chain.
///
/// # Arguments
///
/// * `items` - Program data items slice.
/// * `item_id` - Candidate leaf [`DataItemId`].
/// * `quals` - Outer-ward `OF`/`IN` qualifier symbols.
#[must_use]
fn item_matches_qualifiers(items: &[HirDataItem], item_id: DataItemId, quals: &[SymbolId]) -> bool {
    let mut cur = items
        .get(item_id.as_u32() as usize)
        .and_then(|it| it.parent);
    for &q in quals {
        let mut found = false;
        while let Some(pid) = cur {
            let parent_opt = items.get(pid.as_u32() as usize);
            cur = parent_opt.and_then(|p| p.parent);
            if parent_opt.is_some_and(|p| p.name == Some(q)) {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

/// Registers `INDEXED BY` index-names as implicit `HirType::Index` items in `out` and `ctx.symtab`.
///
/// # Arguments
///
/// * `names` - `INDEXED BY` symbol slice.
/// * `occ_span` - Span of the `OCCURS` clause.
/// * `idx_scope` - `(table_item_id, table_qualifiers, visibility)` tuple.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn register_indexed_by(
    names: &[SymbolId],
    occ_span: SourceSpan,
    idx_scope: (Option<DataItemId>, &[SymbolId], GlobalVisibility),
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Vec<DataItemId> {
    let (_table_parent, table_quals, visibility) = idx_scope;
    let mut ids = Vec::with_capacity(names.len());
    let mut seen_on_clause = BTreeSet::new();
    for &idx_sym in names {
        let id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
        ids.push(id);
        let dup_same_clause = !seen_on_clause.insert(idx_sym);
        let dup_unqualifiable = ctx
            .symtab
            .scope(ctx.scope)
            .and_then(|s| s.by_name.get(&idx_sym))
            .is_some_and(|list| list.iter().any(|c| c.qualifiers == table_quals));
        if dup_same_clause || dup_unqualifiable {
            let lbl = ctx.interner.resolve_original(idx_sym).unwrap_or("index");
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(occ_span),
                format!("duplicate index-name `{lbl}`"),
            ));
        } else if ctx
            .symtab
            .scope(ctx.scope)
            .is_some_and(|s| s.by_name.contains_key(&idx_sym))
        {
            let lbl = ctx.interner.resolve_original(idx_sym).unwrap_or("index");
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(occ_span),
                format!("redefinition of `{lbl}`"),
            ));
        }
        let init_val = ctx
            .interner
            .intern("1")
            .ok()
            .map(|text| HirConstValue::Decimal {
                text,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            });
        out.items.push(HirDataItem {
            id,
            scope: ctx.scope,
            name: Some(idx_sym),
            level: LevelNumber::Independent77,
            parent: None,
            children: Vec::new(),
            section: HirStorageSection::WorkingStorage,
            ty: HirType::Index,
            byte_offset: ByteOffset::ZERO,
            total_byte_size: 8,
            dimensions: Vec::new(),
            redefines: None,
            initial_value: init_val,
            span: occ_span,
        });
        ctx.symtab.insert_symbol(
            ctx.scope,
            idx_sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(id),
                qualifiers: table_quals.to_vec(),
                visibility,
            },
        );
    }
    ids
}

/// Builds the ancestor qualifier chain (`[immediate_parent, ..., root_01, optional_fd]`) from `stack`.
///
/// # Arguments
///
/// * `stack` - Ancestor group stack.
/// * `file_qual` - Optional enclosing `FD` file name symbol.
#[must_use]
fn build_qualifiers(stack: &[AncestorFrame], file_qual: Option<SymbolId>) -> Vec<SymbolId> {
    let mut quals: Vec<SymbolId> = stack.iter().rev().filter_map(|f| f.name).collect();
    if let Some(fq) = file_qual {
        quals.push(fq);
    }
    quals
}

/// Converts a [`ValueAtom`] into [`HirConstValue`].
///
/// # Arguments
///
/// * `atom` - AST value atom.
/// * `scope` - Lookup scope for constant identifiers.
/// * `symtab` - Symbol table.
#[must_use]
pub fn atom_to_hir_const(
    atom: &ValueAtom,
    scope: ScopeId,
    symtab: &SymbolTable,
) -> Option<HirConstValue> {
    match atom {
        ValueAtom::String { bytes, .. } => Some(HirConstValue::Bytes(bytes.clone())),
        ValueAtom::Integer(sym) => Some(HirConstValue::Decimal {
            text: *sym,
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        }),
        ValueAtom::Decimal {
            digits,
            scale,
            sign,
        } => {
            let hsign = match sign {
                coblang_syntax::LiteralSign::Unsigned => HirDecimalSign::UnsignedOrEmbedded,
                coblang_syntax::LiteralSign::Positive => HirDecimalSign::Positive,
                coblang_syntax::LiteralSign::Negative => HirDecimalSign::Negative,
            };
            Some(HirConstValue::Decimal {
                text: *digits,
                scale: *scale,
                sign: hsign,
            })
        }
        ValueAtom::Float(sym) => Some(HirConstValue::Float(*sym)),
        ValueAtom::Figurative(fig) => {
            let hf = match fig {
                FigurativeValue::Zero => HirFigurative::Zero,
                FigurativeValue::Space => HirFigurative::Space,
                FigurativeValue::HighValue => HirFigurative::HighValue,
                FigurativeValue::LowValue => HirFigurative::LowValue,
                FigurativeValue::Quote => HirFigurative::Quote,
                FigurativeValue::Null => HirFigurative::Null,
                FigurativeValue::All(b) => HirFigurative::All(b.clone()),
            };
            Some(HirConstValue::Figurative(hf))
        }
        ValueAtom::Identifier(sym) => match symtab.resolve_symbol_silent(scope, *sym, &[]) {
            Some(ResolvedSymbol::Constant(c)) => Some(c),
            _ => None,
        },
    }
}

/// Returns `true` if the next non-`88` entry in `entries[idx + 1..]` has hierarchy level `> lvl`.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `idx` - Current entry index.
/// * `lvl` - Current numeric level.
#[must_use]
fn has_subordinate_hierarchy_child(entries: &[DataEntry], idx: usize, lvl: u8) -> bool {
    let mut scan = idx + 1;
    while let Some(next) = entries.get(scan) {
        match next.level {
            LevelNumber::Condition88 | LevelNumber::Constant78 => scan += 1,
            LevelNumber::Hierarchy(next_lvl) => return next_lvl > lvl,
            _ => return false,
        }
    }
    false
}

/// Returns `true` if `entries[idx]` (`77`) is illegally followed by a `02`..`49` subordinate entry.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `idx` - Current `77` entry index.
#[must_use]
fn next_non_88_is_subordinate(entries: &[DataEntry], idx: usize) -> bool {
    let mut scan = idx + 1;
    while let Some(next) = entries.get(scan) {
        match next.level {
            LevelNumber::Condition88 | LevelNumber::Constant78 => scan += 1,
            LevelNumber::Hierarchy(lvl) => return lvl > 1,
            LevelNumber::Renames66 | LevelNumber::Independent77 => return false,
        }
    }
    false
}

/// Rounds `offset` up to the next multiple of `align` (`align <= 1` returns `offset` unchanged).
///
/// # Arguments
///
/// * `offset` - Unaligned byte offset.
/// * `align` - Byte alignment boundary.
#[must_use]
const fn align_offset_up(offset: u32, align: u32) -> u32 {
    if align <= 1 {
        offset
    } else {
        let rem = offset % align;
        if rem == 0 {
            offset
        } else {
            offset.saturating_add(align - rem)
        }
    }
}

/// Applies dialect-exact `SYNCHRONIZED` alignment padding to `offset` via [`SyncDialectRule`].
///
/// # Arguments
///
/// * `offset` - Unaligned byte offset.
/// * `sync` - Effective `SYNCHRONIZED` mode.
/// * `usage` - Effective `USAGE` kind on the item, if any.
/// * `ty` - Target [`HirType`].
/// * `dialect` - Active [`DialectConfig`].
#[must_use]
fn apply_sync_alignment(
    offset: u32,
    sync: SyncAlignment,
    usage: Option<&UsageKind>,
    ty: &HirType,
    dialect: &DialectConfig,
) -> u32 {
    let rule = SyncDialectRule::from_dialect_config(dialect);
    let align = rule.alignment_for_item(sync, usage, ty);
    align_offset_up(offset, align)
}

/// Returns `true` when `ty` is an unsigned numeric representation.
///
/// # Arguments
///
/// * `ty` - Target [`HirType`].
#[must_use]
const fn is_unsigned_numeric(ty: &HirType) -> bool {
    match ty {
        HirType::ZonedDecimal { sign, .. } => {
            matches!(sign, coblang_hir::NumericSignSpec::Unsigned)
        }
        HirType::PackedDecimal { sign, .. } | HirType::BinaryInt { sign, .. } => {
            matches!(sign, Signedness::Unsigned)
        }
        _ => false,
    }
}

/// Replaces `(...)` repetition factors containing level-`78` integer constants with decimal counts.
///
/// # Arguments
///
/// * `raw` - Raw `PICTURE` string.
/// * `span` - `PICTURE` clause source span.
/// * `ctx` - Active section layout context.
#[must_use]
fn substitute_picture_const_repetitions(
    raw: &str,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) -> String {
    if !raw.contains('(') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(open) = rest.find('(') {
        out.push_str(rest.get(..=open).unwrap_or(""));
        let after_open = rest.get(open + 1..).unwrap_or("");
        let Some(close) = after_open.find(')') else {
            out.push_str(after_open);
            return out;
        };
        let inner = after_open.get(..close).unwrap_or("").trim();
        if !inner.is_empty()
            && !inner.bytes().all(|b| b.is_ascii_digit())
            && let Some(val) = eval_pic_const_expr(inner, ctx)
        {
            if val > 0 {
                out.push_str(&val.to_string());
            } else {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    format!("'{inner}' is not an unsigned positive integer"),
                ));
                out.push('1');
            }
        } else {
            out.push_str(after_open.get(..close).unwrap_or(""));
        }
        out.push(')');
        rest = after_open.get(close + 1..).unwrap_or("");
    }
    out.push_str(rest);
    out
}

/// Evaluates an additive/multiplicative integer expression over literals and level-`78` constants inside `PIC (...)`.
///
/// # Arguments
///
/// * `expr` - Trimmed expression inside `(...)`.
/// * `ctx` - Active section layout context.
#[must_use]
fn eval_pic_const_expr(expr: &str, ctx: &SectionLayoutCtx<'_>) -> Option<i128> {
    let s = expr.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((lhs, rhs)) = s.rsplit_once('+')
        && !lhs.trim().is_empty()
    {
        return eval_pic_const_expr(lhs, ctx)?.checked_add(eval_pic_const_expr(rhs, ctx)?);
    }
    if let Some((lhs, rhs)) = s.rsplit_once('*') {
        return eval_pic_const_expr(lhs, ctx)?.checked_mul(eval_pic_const_expr(rhs, ctx)?);
    }
    if let Ok(v) = s.parse::<i128>() {
        return Some(v);
    }
    let sym = ctx.interner.lookup(s)?;
    let ResolvedSymbol::Constant(HirConstValue::Decimal { text, scale, sign }) =
        ctx.symtab.resolve_symbol_silent(ctx.scope, sym, &[])?
    else {
        return None;
    };
    if scale.get() != 0 {
        return None;
    }
    let orig = ctx.interner.resolve_original(text).ok()?.trim();
    let is_neg = sign == HirDecimalSign::Negative || orig.starts_with('-');
    let mag = orig.trim_start_matches(['+', '-']).parse::<i128>().ok()?;
    Some(if is_neg { -mag } else { mag })
}

/// Unit tests for `SyncDialectRule`, `OCCURS`/`ODO`/`ODOSLIDE`, `REDEFINES`/`66 RENAMES`, and `VALUE` layout validation.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use coblang_common::SourceFormat;
    use coblang_diag::{BinarySizePolicy, FeatureDisposition, SourceMap, WarningPolicy};
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_syntax::ast::CompilationUnit;
    use coblang_syntax::parse_preprocessed_unit;

    /// Solves free-form COBOL `src` under `dcfg` and returns `(SolvedDataLayout, Vec<String>)`.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-form COBOL source text.
    /// * `dcfg` - Active [`DialectConfig`].
    fn solve_src(src: &str, dcfg: &DialectConfig) -> Result<(SolvedDataLayout, Vec<String>)> {
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let mut pol = WarningPolicy::new();
        pol.apply_cli_flag("-Wall")?;
        pol.apply_cli_flag("-Wredefinition")?;
        let mut sink = DiagnosticSink::new(pol, 250);
        let resolver = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let pp =
            preprocess_source_file("lay.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
        let grp = parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink)?;
        let mut symtab = SymbolTable::default();
        let scope = symtab.create_scope(None);
        let data = match grp.units.into_iter().next() {
            Some(CompilationUnit::Program(p)) => p.data,
            _ => DataDivision::default(),
        };
        let out = solve_data_division(
            &data,
            scope,
            PictureContext::default(),
            dcfg,
            &mut symtab,
            &mut interner,
            &mut sink,
        )?;
        let msgs = sink
            .diagnostics()
            .iter()
            .map(|d| d.message.clone())
            .collect();
        Ok((out, msgs))
    }

    /// Exercises `SyncDialectRule` alignment tables and custom/disabled special registers.
    #[test]
    fn sync_dialect_rules_and_register_overrides() -> Result<()> {
        let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
        assert_eq!(
            SyncDialectRule::from_dialect_config(&iso),
            SyncDialectRule::Cobol2002
        );
        let mut ignored_cfg = DialectConfig::for_dialect(Dialect::Gnu);
        let _ = ignored_cfg.feature_rules.insert(
            String::from("synchronized-clause"),
            FeatureDisposition::Ignore,
        );
        assert_eq!(
            SyncDialectRule::from_dialect_config(&ignored_cfg),
            SyncDialectRule::Ignored
        );
        let mf_no = DialectConfig::for_dialect(Dialect::MicroFocus);
        assert_eq!(
            SyncDialectRule::from_dialect_config(&mf_no),
            SyncDialectRule::MicroFocus
        );
        let mut mf_ibm = DialectConfig::for_dialect(Dialect::MicroFocus);
        mf_ibm.binary_size = BinarySizePolicy::TwoFourEight;
        assert_eq!(
            SyncDialectRule::from_dialect_config(&mf_ibm),
            SyncDialectRule::IbmDefault
        );
        assert_eq!(
            SyncDialectRule::Ignored.alignment_for_item(
                SyncAlignment::SyncLeft,
                None,
                &HirType::Pointer,
            ),
            1
        );

        let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TSYNC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 MY-REG PIC X(4).
01 TALLY PIC 999 VALUE 1.
01 G-SYNC.
   05 C1 PIC X.
   05 B2 PIC S9(4) COMP SYNC.
   05 B4 PIC S9(9) COMP SYNC.
   05 B8 PIC S9(18) COMP SYNC.
   05 F4 USAGE COMP-1 SYNC.
   05 F8 USAGE COMP-2 SYNC.
   05 P8 USAGE POINTER SYNC.
PROCEDURE DIVISION.
    STOP RUN.
";
        let mut cfg = DialectConfig::for_dialect(Dialect::Ibm);
        let _ = cfg.custom_registers.insert(String::from("MY-REG"));
        let _ = cfg.disabled_registers.insert(String::from("RETURN-CODE"));
        let (_, msgs_ibm) = solve_src(src, &cfg)?;
        assert!(
            msgs_ibm
                .iter()
                .any(|m| m.contains("redefinition of `MY-REG`"))
        );
        let _ = solve_src(src, &iso)?;
        let _ = solve_src(src, &mf_no)?;
        Ok(())
    }

    /// Exercises `OCCURS`, `ODO`, `ODOSLIDE`, `OCCURS UNBOUNDED`, and `INDEXED BY` diagnostics.
    #[test]
    fn occurs_odo_odoslide_and_unbounded_rules() -> Result<()> {
        let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TOCC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 BAD-UNB OCCURS 0 TO UNBOUNDED DEPENDING ON N1 PIC X.
01 N1 PIC 99.
01 BAD-ALPHA PIC XX.
01 G1.
   05 T1 OCCURS 5 TO 2 DEPENDING ON BAD-ALPHA INDEXED BY IDX1 ASCENDING KEY IS K1.
      10 K1 PIC X.
   05 T2 OCCURS 1 TO 4.
      10 C2 PIC X.
01 G2.
   05 ODO-A OCCURS 1 TO 3 DEPENDING ON N1 PIC X.
   05 N2 PIC 99.
   05 ODO-B OCCURS 1 TO 3 DEPENDING ON N2 PIC X.
01 G3.
   05 P-OCC OCCURS 3.
      10 NEST-ODO OCCURS 1 TO 2 DEPENDING ON N1 PIC X.
LINKAGE SECTION.
01 LK-ROOT.
   05 LK-CNT PIC 999.
   05 LK-UNB OCCURS 0 TO UNBOUNDED DEPENDING ON LK-CNT PIC X(3).
PROCEDURE DIVISION.
    STOP RUN.
";
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let (out_gnu, msgs_gnu) = solve_src(src, &gnu)?;
        assert!(!out_gnu.dynamic_length_items.is_empty());
        assert!(msgs_gnu.iter().any(|m| m.contains("LINKAGE SECTION")));
        assert!(msgs_gnu.iter().any(|m| m.contains("elementary integer")));
        assert!(msgs_gnu.iter().any(|m| m.contains("INDEXED")));

        let mut slide = DialectConfig::for_dialect(Dialect::Gnu);
        slide.odo_slide = coblang_diag::OdoSlidePolicy::SlideVariablyLocated;
        let (_, msgs_slide) = solve_src(src, &slide)?;
        assert!(
            msgs_slide
                .iter()
                .any(|m| m.contains("does not have a fixed location"))
        );
        Ok(())
    }

    /// Exercises `REDEFINES`, IBM pointer promotion, `66 RENAMES`, `VALUE` tables, and implicit `PICTURE` inference.
    #[test]
    fn redefines_renames_value_and_implicit_picture() -> Result<()> {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TRED.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-LEN VALUE 4.
01 CONST-ITEM PIC X(K-LEN + 2 * 1).
01 IMP-STR VALUE "HELLO".
01 IMP-INT VALUE -123.
01 IMP-DEC VALUE 12.34.
01 IBM-W PIC S9(9) COMP.
01 IBM-P REDEFINES IBM-W USAGE POINTER.
01 R-BASE PIC XX.
01 R-MID PIC X.
01 R-CHAIN REDEFINES R-BASE PIC X(4).
01 R-SUB-GRP.
   05 S-BASE PIC X.
   05 S-BIG REDEFINES S-BASE PIC XXX VALUE "ABC".
01 TBL-GRP.
   05 TBL-EL PIC 99 OCCURS 2 VALUES ARE 10 20 30.
01 REN-GRP.
   05 A1 PIC X.
   05 A2 PIC X.
66 R-REV RENAMES A2 THRU A1.
PROCEDURE DIVISION.
    STOP RUN.
"#;
        let ibm = DialectConfig::for_dialect(Dialect::Ibm);
        let (_, msgs_ibm) = solve_src(src, &ibm)?;
        assert!(msgs_ibm.iter().any(|m| m.contains("implicit picture")));
        assert!(msgs_ibm.iter().any(|m| m.contains("REDEFINES")));
        assert!(
            msgs_ibm
                .iter()
                .any(|m| m.contains("RENAMES") || m.contains("THRU"))
        );
        Ok(())
    }

    /// Exercises `TYPEDEF`, `TYPE`, `SAME AS`, `IS SPECIAL-NAMES CRT STATUS`, and non-matching level hierarchies.
    #[test]
    fn typedef_same_as_crt_status_and_level_hierarchy() -> Result<()> {
        let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TTYP.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CRT STATUS IS CRT-S1
    CURSOR IS CUR-S1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 T-PAIR IS TYPEDEF.
   05 P-A PIC X(2).
   05 P-B PIC 9(2).
05 BAD-TD IS TYPEDEF PIC X.
01 INST-1 TYPE T-PAIR.
77 INST-77 TYPE T-PAIR.
01 INST-BAD TYPE NO-SUCH-TYPE.
01 G-OCC-SYNC.
   05 SUB-OCC OCCURS 2.
      10 S-CH PIC X.
      10 S-WD PIC S9(4) COMP SYNC.
01 IRR-GRP.
   05 I-A.
      10 I-SUB PIC X.
   03 I-B PIC X.
01 BASE-EL PIC X(4).
01 SAME-OK SAME AS BASE-EL.
01 SAME-SELF SAME AS SAME-SELF.
01 SAME-CLAUSE SAME AS BASE-EL PIC X.
01 SAME-SUB SAME AS BASE-EL.
   05 SUB-AFTER PIC X.
77 SAME-77-GRP SAME AS IRR-GRP.
01 CRT-S1 PIC 99 IS SPECIAL-NAMES CRT STATUS.
01 CRT-S2 PIC XX IS SPECIAL-NAMES CRT STATUS.
01 CRT-G1 IS SPECIAL-NAMES CRT STATUS.
   05 CG-A PIC XX.
01 CRT-PTR USAGE POINTER IS SPECIAL-NAMES CRT STATUS.
01 CUR-S1 PIC 9(4) IS SPECIAL-NAMES CURSOR.
PROCEDURE DIVISION.
    STOP RUN.
";
        let mut strict_iso = DialectConfig::for_dialect(Dialect::Cobol2014);
        let _ = strict_iso.feature_rules.insert(
            String::from("same-as-clause"),
            FeatureDisposition::Unconformable,
        );
        let (_, msgs_iso) = solve_src(src, &strict_iso)?;
        assert!(msgs_iso.iter().any(|m| m.contains("TYPEDEF")));
        assert!(msgs_iso.iter().any(|m| m.contains("SAME AS")));
        assert!(msgs_iso.iter().any(|m| m.contains("CRT STATUS")));
        assert!(msgs_iso.iter().any(|m| m.contains("no previous data item")));

        let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
        let _ = solve_src(src, &c23)?;
        let ibm = DialectConfig::for_dialect(Dialect::Ibm);
        let _ = solve_src(src, &ibm)?;
        Ok(())
    }

    /// Exercises `66 RENAMES` spanning pointer/ODO/88/78, `88` literal capacity warnings, and `VALUES ARE` / `OCCURS` relaxations.
    #[test]
    fn renames_88_capacity_and_relaxed_occurs_values() -> Result<()> {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TREN88.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-C78 VALUE 5.
01 TOP-OCC OCCURS 2 PIC X.
01 SCALAR-PLURAL PIC 99 VALUES ARE 12.
01 GRP-VAL VALUE 123.
   05 GV-1 PIC XXX.
01 C-NUM PIC 99.
   88 C-INT-BIG VALUE 999.
   88 C-INT-BIG VALUE 12.345.
   88 C-DEC-BIG VALUE 999.9.
01 C-STR PIC XX.
   88 C-STR-BIG VALUE "ABCD".
01 REC-A.
   05 A-FIRST PIC X.
   05 A-PTR USAGE POINTER.
   05 A-CNT PIC 9.
   05 A-ODO OCCURS 1 TO 2 DEPENDING ON A-CNT PIC X.
   05 A-LAST PIC X.
66 R-SPAN RENAMES A-FIRST THRU A-LAST.
66 R-88 RENAMES C-INT-BIG.
66 R-78 RENAMES K-C78.
66 R-SELF RENAMES A-FIRST THRU A-FIRST.
LINKAGE SECTION.
01 LK-NO-DEP OCCURS 0 TO UNBOUNDED PIC X.
PROCEDURE DIVISION.
    STOP RUN.
"#;
        let mut warn_occ = DialectConfig::for_dialect(Dialect::Cobol2014);
        let _ = warn_occ.feature_rules.insert(
            String::from("top-level-occurs-clause"),
            FeatureDisposition::Warning,
        );
        let (_, msgs_iso) = solve_src(src, &warn_occ)?;
        assert!(msgs_iso.iter().any(|m| m.contains("POINTER")));
        assert!(msgs_iso.iter().any(|m| m.contains("OCCURS DEPENDING")));
        assert!(msgs_iso.iter().any(|m| m.contains("condition-name")));
        assert!(msgs_iso.iter().any(|m| m.contains("constant")));
        assert!(msgs_iso.iter().any(|m| m.contains("VALUES ARE")));

        let mut relaxed = DialectConfig::for_dialect(Dialect::Gnu);
        relaxed.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        relaxed.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
        let _ = solve_src(src, &relaxed)?;
        Ok(())
    }

    /// Exercises empty `PIC.`, `78 ... GLOBAL` constants, and negative/positive constant `PICTURE` factors.
    #[test]
    fn empty_pic_global_78_and_signed_pic_constants() -> Result<()> {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TPIC78.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-GLOB GLOBAL VALUE "GLOBP1".
78 K-LOC VALUE "LOC1".
01 K-C01 CONSTANT GLOBAL "C01".
01 NEG-INT CONSTANT -1.
78 NEG-DEC VALUE -2.
01 POS-INT CONSTANT 4.
01 EMPTY-PIC PIC.
01 BAD-NEG-1 PIC X(NEG-INT).
01 BAD-NEG-2 PIC X(NEG-DEC).
01 GOOD-POS PIC X(POS-INT).
PROCEDURE DIVISION.
    STOP RUN.
"#;
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let (_, msgs) = solve_src(src, &gnu)?;
        assert!(
            msgs.iter()
                .any(|m| m.contains("is not an unsigned positive integer"))
        );
        Ok(())
    }
}
