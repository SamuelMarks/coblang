//! Data Division level-hierarchy normalization, byte-exact layout, `REDEFINES`, `66 RENAMES`, `OCCURS`/`ODO`, and `VALUE` validation.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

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
    BlankWhenZeroMode, DataDivision, DataEntry, DataEntryName, ExternalLinkage, FigurativeValue,
    GlobalVisibility, JustificationMode, KeyOrder, OccursClause, OccursUpperBound, ResidencyKind,
    SyncAlignment, UsageKind, ValueAtom, ValueClause,
};

use crate::picture::{ElementaryClauses, PictureContext, compile_elementary_type_with_cobol60};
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

/// Resolved ISO-2002 `OCCURS ... VARYING index-name [FROM init] [BY step]` binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SolvedVaryingSpec {
    /// Target index or integer [`DataItemId`] stepped across each table occurrence.
    pub index_item: DataItemId,
    /// Optional `FROM` initial value atom (defaults to `1`).
    pub from: Option<ValueAtom>,
    /// Optional `BY` step value atom (defaults to `1`).
    pub by: Option<ValueAtom>,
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
    /// Read-only data items declared inside a CODASYL `CONSTANT SECTION` (`COBOL-60`..=`COBOL-65`).
    pub constant_section_items: BTreeSet<DataItemId>,
    /// Resolved `COMMUNICATION SECTION` `CD` descriptors and primary buffer item IDs.
    pub comm_cds: Vec<coblang_hir::HirCommCd>,
    /// Set of `01` overlay record [`DataItemId`]s declared under `COMMUNICATION SECTION` `CD`s.
    pub comm_overlay_roots: BTreeSet<DataItemId>,
    /// Static upper occurrence bound per `INDEXED BY` [`DataItemId`].
    pub indexed_by_max: std::collections::BTreeMap<DataItemId, u32>,
    /// Recorded `IS TYPEDEF` template entry slices indexed by canonical/original [`SymbolId`].
    pub typedefs: std::collections::BTreeMap<SymbolId, Vec<DataEntry>>,
    /// Solved static byte size of each `IS TYPEDEF` template indexed by [`SymbolId`].
    pub typedef_sizes: std::collections::BTreeMap<SymbolId, u32>,
    /// Nominal `IS TYPEDEF [IS] STRONG` type [`SymbolId`]s (`ISO/IEC 1989:2002`).
    pub strong_typedefs: BTreeSet<SymbolId>,
    /// Per-item ISO-2002 `USAGE OBJECT REFERENCE` modifiers (`FACTORY OF`, `ONLY`).
    pub obj_ref_modifiers:
        std::collections::BTreeMap<DataItemId, coblang_syntax::ast::ObjectRefModifiers>,
    /// ISO-2014 `OCCURS DYNAMIC` table descriptors owned by this unit.
    pub dynamic_tables: Vec<coblang_hir::HirDynamicTableSpec>,
    /// Maps an `OCCURS DYNAMIC` `CAPACITY` [`DataItemId`] to its owning table [`DataItemId`].
    pub dyntbl_by_cap_item: std::collections::BTreeMap<DataItemId, DataItemId>,
    /// Maps an `OCCURS DYNAMIC` table [`DataItemId`] to its index in `dynamic_tables`.
    pub dyntbl_by_table_item: std::collections::BTreeMap<DataItemId, usize>,
    /// Set of [`DataItemId`]s declared with ISO-2014 `USAGE FUNCTION-POINTER`.
    pub fn_ptr_items: BTreeSet<DataItemId>,
    /// Optional function prototype [`SymbolId`] bound to each `USAGE FUNCTION-POINTER` [`DataItemId`].
    pub fn_ptr_prototypes: std::collections::BTreeMap<DataItemId, SymbolId>,
    /// Set of [`DataItemId`]s declared with ISO-2023 `USAGE ASYNC-HANDLE`.
    pub async_handle_items: BTreeSet<DataItemId>,
    /// Resolved `(table_item_id, dim_idx)` -> [`SolvedVaryingSpec`] bindings for `OCCURS ... VARYING`.
    pub occurs_varying: std::collections::BTreeMap<(DataItemId, usize), Vec<SolvedVaryingSpec>>,
    /// Resolved ISO 2023 `PICTURE L` items mapping item [`DataItemId`] to `(depending_on_item_id, filler_ordinal_1based)`.
    pub pic_l_depending: std::collections::BTreeMap<DataItemId, (DataItemId, u32)>,
    /// Deferred `(pic_l_item_id, depending_path, span, filler_ordinal)` records resolved after all items exist.
    pending_pic_l: Vec<(DataItemId, Vec<SymbolId>, SourceSpan, u32)>,
    /// Next 1-based synthetic `'FILLER n'` ordinal assigned to a `PICTURE L` item.
    next_pic_l_ordinal: u32,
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

/// Structural arity of a `DATA DIVISION` entry (`Group` vs `Elementary`).
#[derive(Debug, Clone, Copy)]
enum EntryKind {
    /// Elementary leaf item with no subordinate `02`..`49` children.
    Elementary,
    /// Group item enclosing one or more subordinate `02`..`49` children.
    Group,
}

/// Whether a data entry is declared on or subordinate to a `REDEFINES` clause.
#[derive(Debug, Clone, Copy)]
enum RedefinesNesting {
    /// Normal non-redefining storage allocation.
    Direct,
    /// Item itself or an enclosing group carries `REDEFINES`.
    UnderRedefines,
}

/// Whether a data entry is declared on or subordinate to an `OCCURS DEPENDING ON` table.
#[derive(Debug, Clone, Copy)]
enum OdoNesting {
    /// Static occurrence hierarchy (`0` or fixed `OCCURS` only).
    FixedBounds,
    /// Item itself or an enclosing group carries `OCCURS DEPENDING ON`.
    UnderOdo,
}

/// Whether a specific data entry carries its own `OCCURS DEPENDING ON` clause.
#[derive(Debug, Clone, Copy)]
enum OwnOdoPresence {
    /// Entry does not carry `OCCURS DEPENDING ON`.
    Absent,
    /// Entry carries `OCCURS ... DEPENDING ON`.
    Present,
}

/// Whether an open ancestor group frame encloses the current hierarchy entry.
#[derive(Clone, Copy)]
enum HierarchyParentState {
    /// Entry sits at the root of the section stack.
    RootLevel,
    /// Entry has at least one enclosing parent group frame.
    HasEnclosingGroup,
}

/// Endpoint role in a `66 RENAMES target [THRU end]` clause.
#[derive(Clone, Copy)]
enum RenamesEndpointRole {
    /// Leading `RENAMES <from>` target.
    FromStart,
    /// Trailing `THRU <end>` target.
    ThruEnd,
}

/// Structural context of an entry carrying a `VALUE` clause.
#[derive(Clone, Copy)]
struct ValueClauseScope {
    /// Elementary vs group arity.
    kind: EntryKind,
    /// Direct vs `REDEFINES` nesting.
    redefines: RedefinesNesting,
    /// Fixed vs `OCCURS DEPENDING ON` nesting.
    odo: OdoNesting,
}

/// Active ancestor stack frame during hierarchical `01`..`49` layout traversal.
#[derive(Debug, Clone)]
struct AncestorFrame {
    /// Numeric hierarchy level (`1`..=`49`).
    level: u8,
    /// Original source-declared hierarchy level (`1`..=`49`, e.g. `49` before group normalization).
    declared_level: u8,
    /// `DataItemId` of the group item.
    item_id: DataItemId,
    /// Optional group name symbol (for qualification).
    name: Option<SymbolId>,
    /// Optional explicit/inherited `USAGE` on the group.
    usage: Option<UsageKind>,
    /// Explicit `(group_name, usage)` declared on this group or an enclosing ancestor (`syn_misc/0128`).
    explicit_group_usage: Option<(Option<SymbolId>, UsageKind)>,
    /// Optional explicit/inherited `SIGN` clause on the group.
    sign: Option<coblang_syntax::ast::SignClause>,
    /// Inherited `SYNCHRONIZED` mode on the group.
    sync: SyncAlignment,
    /// Maximum `SYNCHRONIZED` byte alignment of descendants when this group has its own `OCCURS`.
    occurs_sync_align: u32,
    /// Inherited `GLOBAL` visibility.
    visibility: GlobalVisibility,
    /// Whether this group or an ancestor carries `REDEFINES`.
    redefines_nesting: RedefinesNesting,
    /// Whether this group or an ancestor carries `OCCURS DEPENDING ON`.
    odo_nesting: OdoNesting,
    /// Accumulated table dimensions above children.
    dims: Vec<HirOccursDim>,
    /// Starting byte offset of this group within its `01` record.
    start_offset: u32,
    /// Current high-water byte offset inside this group.
    cursor_offset: u32,
    /// Whether this group itself carries `OCCURS DEPENDING ON`.
    own_odo: OwnOdoPresence,
    /// Span of this group's own `OCCURS` clause, if present.
    own_occurs_span: Option<SourceSpan>,
    /// Optional `(value_span, byte_len)` for post-close group `VALUE` length validation.
    group_value_len_check: Option<(SourceSpan, usize)>,
    /// Subordinate variably-sized ODO child state inside this group.
    variable_child_state: VariableChildState,
}

/// Shared compiler tables and dialect state threaded into [`solve_data_division_with_preload`].
#[derive(Debug)]
pub struct DataLayoutEnv<'a> {
    /// Active [`DialectConfig`].
    pub dialect: &'a DialectConfig,
    /// Shared [`SymbolTable`].
    pub symtab: &'a mut SymbolTable,
    /// Shared [`SymbolInterner`].
    pub interner: &'a mut SymbolInterner,
    /// Diagnostic sink.
    pub sink: &'a mut DiagnosticSink,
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
fn solve_file_section_fds(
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
fn solve_communication_section_cds(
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
    let _ignored = solve_entry_slice_with_ids(entries, out, ctx);
}

/// Outcome of [`try_dispatch_type_role_entry`] on `work[idx]`.
enum TypeRoleDispatch {
    /// Regular `DataInstance`: fall through to standard level-based layout.
    NotHandled,
    /// Handled (`Typedef`, `SameAs`, `Like`, or invalid `TypeInstance`): advance cursor to `next_idx`.
    AdvanceTo(usize),
    /// Expanded a `TypeInstance`: replace `work[idx..replace_end]` with `expanded` and re-evaluate `idx`.
    SpliceExpanded {
        /// Exclusive end index in `work` being replaced.
        replace_end: usize,
        /// Expanded concrete `DataEntry` list.
        expanded: Vec<DataEntry>,
    },
}

/// Origin of an entry inside [`solve_entry_slice_with_ids`]'s mutable work queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkEntryOrigin {
    /// Entry appeared directly in the parsed `DATA DIVISION` source slice.
    SourceWritten,
    /// Entry was spliced in from an expanded `TYPEDEF` template.
    SplicedTemplate,
}

/// Cursor over an active [`DataEntry`] inside [`solve_entry_slice_with_ids`].
struct TypeRoleCursor<'a> {
    /// Active work slice.
    entries: &'a [DataEntry],
    /// Current entry index.
    idx: usize,
    /// Whether `entry` came from source or a spliced `TYPEDEF` template.
    origin: WorkEntryOrigin,
    /// Cloned [`DataEntry`] at `entries[idx]`.
    entry: &'a DataEntry,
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
fn try_dispatch_type_role_entry(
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
    let mut work: Vec<DataEntry> = entries.to_vec();
    let mut orig_indices: Vec<Option<usize>> = (0..entries.len()).map(Some).collect();
    let mut stack: Vec<AncestorFrame> = Vec::new();
    let mut current_01_root: Option<DataItemId> = None;
    let mut current_renames_anchor: Option<DataItemId> = None;
    let mut last_conditional_item: Option<(DataItemId, GlobalVisibility)> = None;
    let mut last_data_item: Option<DataItemId> = None;
    let mut mapped_ids: Vec<Option<DataItemId>> = vec![None; entries.len()];
    let mut idx = 0_usize;

    while let Some(entry) = work.get(idx).cloned() {
        let orig_slot = orig_indices.get(idx).copied().flatten();
        let mut mapped_id = None;
        check_duplicate_clauses(&entry, ctx.sink);
        let origin = if orig_slot.is_some() {
            WorkEntryOrigin::SourceWritten
        } else {
            WorkEntryOrigin::SplicedTemplate
        };
        match try_dispatch_type_role_entry(
            &TypeRoleCursor {
                entries: &work,
                idx,
                origin,
                entry: &entry,
            },
            (
                &mut current_01_root,
                &mut current_renames_anchor,
                &mut last_conditional_item,
            ),
            &mut mapped_id,
            &mut stack,
            out,
            ctx,
        ) {
            TypeRoleDispatch::NotHandled => {}
            TypeRoleDispatch::AdvanceTo(next_idx) => {
                if let Some(slot) = orig_slot {
                    mapped_ids
                        .get_mut(slot)
                        .into_iter()
                        .for_each(|m| *m = mapped_id);
                }
                idx = next_idx;
                continue;
            }
            TypeRoleDispatch::SpliceExpanded {
                replace_end,
                expanded,
            } => {
                let new_orig: Vec<Option<usize>> = core::iter::once(orig_slot)
                    .chain(core::iter::repeat_n(None, expanded.len().saturating_sub(1)))
                    .collect();
                let _ignored = work.splice(idx..replace_end, expanded);
                let _ignored = orig_indices.splice(idx..replace_end, new_orig);
                continue;
            }
        }

        mapped_id = dispatch_non_type_role_entry(
            &work,
            idx,
            &entry,
            (
                &mut current_01_root,
                &mut current_renames_anchor,
                &mut last_conditional_item,
                &mut last_data_item,
            ),
            &mut stack,
            out,
            ctx,
        );
        if let Some(id) = mapped_id {
            last_data_item = Some(id);
        }
        if let Some(slot) = orig_slot {
            mapped_ids
                .get_mut(slot)
                .into_iter()
                .for_each(|m| *m = mapped_id);
        }
        idx += 1;
    }

    close_stack_to_level(&mut stack, 1, &mut out.items, ctx);
    mapped_ids
}

/// Mutable section anchor cursor `(current_01_root, current_renames_anchor, last_conditional_item, last_data_item)`.
type NonTypeRoleAnchors<'a> = (
    &'a mut Option<DataItemId>,
    &'a mut Option<DataItemId>,
    &'a mut Option<(DataItemId, GlobalVisibility)>,
    &'a mut Option<DataItemId>,
);

/// Mutable hierarchy anchor cursor `(current_01_root, current_renames_anchor, last_conditional_item, last_data_item)`.
type HierarchyAnchors<'a> = (
    &'a mut Option<DataItemId>,
    &'a mut Option<DataItemId>,
    &'a mut Option<(DataItemId, GlobalVisibility)>,
    Option<DataItemId>,
);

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
fn dispatch_non_type_role_entry(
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

/// Cursor over a hierarchical (`01`..`49`) [`DataEntry`] inside [`dispatch_non_type_role_entry`].
struct HierarchyCursor<'a> {
    /// Expanded entry slice.
    work: &'a [DataEntry],
    /// Current index into `work`.
    idx: usize,
    /// Current [`DataEntry`].
    entry: &'a DataEntry,
    /// Numeric hierarchy level (`1`..=`49`).
    lvl: u8,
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
fn handle_hierarchy_entry(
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
fn handle_independent_77_entry(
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
fn close_and_validate_hierarchy_level(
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
fn record_entry_post_hooks(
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
fn has_unparenthesized_pic_l(raw: &str) -> bool {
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
fn validate_and_record_pic_l_entry(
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
fn collect_typedef_template(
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

/// Solves `tpl` in an isolated scratch layout to compute its exact static byte size.
///
/// # Arguments
///
/// * `tpl` - Expanded `TYPEDEF` template entry slice.
/// * `current_out` - Active [`SolvedDataLayout`] supplying previously registered `TYPEDEF`s.
/// * `ctx` - Parent [`SectionLayoutCtx`].
fn measure_typedef_byte_size(
    tpl: &[DataEntry],
    current_out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> u32 {
    let mut scratch_symtab = SymbolTable::default();
    let scratch_scope = scratch_symtab.create_scope(None);
    let mut scratch_sink = DiagnosticSink::new(coblang_diag::WarningPolicy::default(), 16);
    let mut scratch_out = SolvedDataLayout {
        typedefs: current_out.typedefs.clone(),
        typedef_sizes: current_out.typedef_sizes.clone(),
        strong_typedefs: current_out.strong_typedefs.clone(),
        ..SolvedDataLayout::default()
    };
    let mut scratch_ctx = SectionLayoutCtx {
        scope: scratch_scope,
        section: HirStorageSection::WorkingStorage,
        file_qual: None,
        inherited_global: GlobalVisibility::Local,
        pic_ctx: ctx.pic_ctx,
        dialect: ctx.dialect,
        symtab: &mut scratch_symtab,
        interner: ctx.interner,
        sink: &mut scratch_sink,
    };
    let ids = solve_entry_slice_with_ids(tpl, &mut scratch_out, &mut scratch_ctx);
    ids.first()
        .copied()
        .flatten()
        .and_then(|id| scratch_out.items.get(id.as_u32() as usize))
        .map_or(1, |it| it.total_byte_size.max(1))
}

/// Validates dialect conformance, subordinate entries, and clause combinations on a `TYPEDEF` instantiation.
///
/// # Arguments
///
/// * `entry` - Instantiating [`DataEntry`].
/// * `syntax` - `TypeKeyword` (`TYPE [TO]`) vs `UsageKeyword` (`[USAGE]`).
/// * `bad_sub_span` - Span of the first illegal subordinate entry following `entry`, if any.
/// * `ctx` - Layout context.
fn validate_type_instance_clauses(
    entry: &DataEntry,
    syntax: coblang_syntax::ast::TypeInstanceSyntax,
    bad_sub_span: Option<SourceSpan>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match syntax {
        coblang_syntax::ast::TypeInstanceSyntax::UsageKeyword => {
            let default_disp = if matches!(
                ctx.dialect.base_dialect,
                Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol85
            ) {
                coblang_diag::FeatureDisposition::Unconformable
            } else {
                coblang_diag::FeatureDisposition::Ok
            };
            let disp = ctx
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::UsageType)
                .copied()
                .unwrap_or(default_disp);
            if matches!(
                disp,
                coblang_diag::FeatureDisposition::Error
                    | coblang_diag::FeatureDisposition::Unconformable
            ) && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0009DialectUnconformable,
                    Some(entry.span),
                    String::from("`USAGE type-name` does not conform to active dialect"),
                ));
            }
        }
        coblang_syntax::ast::TypeInstanceSyntax::TypeKeyword => {
            let default_disp = if matches!(
                ctx.dialect.base_dialect,
                Dialect::MicroFocus | Dialect::Cobol85 | Dialect::Ibm
            ) {
                coblang_diag::FeatureDisposition::Unconformable
            } else {
                coblang_diag::FeatureDisposition::Ok
            };
            let disp = ctx
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::TypeToClause)
                .copied()
                .unwrap_or(default_disp);
            if matches!(
                disp,
                coblang_diag::FeatureDisposition::Error
                    | coblang_diag::FeatureDisposition::Unconformable
            ) && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0009DialectUnconformable,
                    Some(entry.span),
                    String::from("`TYPE TO` clause does not conform to active dialect"),
                ));
            }
        }
    }
    if let Some(sub_sp) = bad_sub_span {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sub_sp),
            String::from("entry following `TYPE TO` may not be subordinate to it"),
        ));
    }
    if entry.picture.is_some() || entry.usage.is_some() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("illegal combination of `TYPE TO` with other clauses"),
        ));
    }
}

/// Expands a `TYPE` / `USAGE typedef-name` instance entry using `out.typedefs`.
///
/// # Arguments
///
/// * `entry` - Instantiating [`DataEntry`].
/// * `type_sym` - Referenced `TYPEDEF` [`SymbolId`].
/// * `stack` - Active ancestor group stack (used to normalize `49` group instances).
/// * `out` - Current [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn instantiate_typedef_entries(
    entry: &DataEntry,
    type_sym: SymbolId,
    stack: &[AncestorFrame],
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
    let has_hierarchy_children = tpl
        .get(1..)
        .unwrap_or(&[])
        .iter()
        .any(|c| matches!(c.level, LevelNumber::Hierarchy(_)));
    if entry.level == LevelNumber::Independent77 && has_hierarchy_children {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("elementary item expected for level `77` `TYPE`"),
        ));
        return None;
    }
    tpl.first().map(|tpl_root| {
        let max_rel = tpl
            .get(1..)
            .unwrap_or(&[])
            .iter()
            .filter_map(|c| match c.level {
                LevelNumber::Hierarchy(cl) => Some(cl.saturating_sub(1)),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let eff_entry_level = match entry.level {
            LevelNumber::Hierarchy(l)
                if has_hierarchy_children && l.saturating_add(max_rel) > 49 =>
            {
                let norm = stack
                    .last()
                    .map_or(1, |p| p.level.saturating_add(1))
                    .min(40);
                LevelNumber::Hierarchy(norm)
            }
            other => other,
        };
        let mut root_clone = tpl_root.clone();
        root_clone.clause_counts.typedef_origin = if entry.clause_counts.typedef_origin
            == coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild
        {
            coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild
        } else {
            coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedRoot
        };
        if let LevelNumber::Hierarchy(orig_l) = entry.level {
            root_clone.clause_counts.orig_hierarchy_level = orig_l;
        }
        root_clone.level = eff_entry_level;
        root_clone.name = entry.name;
        root_clone.span = entry.span;
        root_clone.picture = root_clone.picture.map(|(sym, _)| (sym, entry.span));
        root_clone.flags.type_role = coblang_syntax::ast::TypeRole::DataInstance;
        apply_typedef_instance_overrides(&mut root_clone, entry, type_sym, out, ctx);
        let base_delta = match eff_entry_level {
            LevelNumber::Hierarchy(l) => l.saturating_sub(1),
            _ => 0,
        };
        let mut expanded = Vec::with_capacity(tpl.len());
        expanded.push(root_clone);
        for child in tpl.get(1..).unwrap_or(&[]) {
            if is_self_referencing_typedef_child(&child.flags.type_role, type_sym) {
                continue;
            }
            let mut ch = child.clone();
            ch.clause_counts.typedef_origin =
                coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild;
            if let LevelNumber::Hierarchy(cl) = ch.level {
                ch.level = LevelNumber::Hierarchy(cl.saturating_add(base_delta).min(49));
            }
            expanded.push(ch);
        }
        expanded
    })
}

/// Transfers instance-site linkage, `OCCURS`, `VALUE`, `REDEFINES`, and `STRONG` type identity onto `root_clone`.
///
/// # Arguments
///
/// * `root_clone` - Cloned root [`DataEntry`] of the `TYPEDEF` template.
/// * `entry` - Instantiating [`DataEntry`].
/// * `type_sym` - Referenced `TYPEDEF` [`SymbolId`].
/// * `out` - Current [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn apply_typedef_instance_overrides(
    root_clone: &mut DataEntry,
    entry: &DataEntry,
    type_sym: SymbolId,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let is_strong = out.strong_typedefs.contains(&type_sym);
    if is_strong {
        root_clone.clause_counts.instantiated_strong_type = Some(type_sym);
    }
    if entry.flags.external != ExternalLinkage::Internal {
        root_clone.flags.external.clone_from(&entry.flags.external);
    }
    if entry.flags.global == GlobalVisibility::Global {
        root_clone.flags.global = GlobalVisibility::Global;
    }
    if entry.flags.residency != ResidencyKind::AutomaticOrStatic {
        root_clone.flags.residency = entry.flags.residency;
    }
    if entry.flags.property.is_some() {
        root_clone.flags.property = entry.flags.property;
    }
    if entry.occurs.is_some() {
        root_clone.occurs.clone_from(&entry.occurs);
    }
    if entry.value.is_some() {
        root_clone.value.clone_from(&entry.value);
    }
    if entry.redefines.is_some() {
        if is_strong {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                String::from("cannot specify `REDEFINES` on a `STRONG` typed item"),
            ));
        }
        root_clone.redefines = entry.redefines;
    }
}

/// Returns `true` when a `TYPEDEF` child directly references its own enclosing `type_sym`.
///
/// # Arguments
///
/// * `role` - Child [`coblang_syntax::ast::TypeRole`].
/// * `type_sym` - Enclosing `TYPEDEF` symbol.
fn is_self_referencing_typedef_child(
    role: &coblang_syntax::ast::TypeRole,
    type_sym: SymbolId,
) -> bool {
    let ref_sym = match role {
        coblang_syntax::ast::TypeRole::TypeInstance { type_sym: ts, .. }
        | coblang_syntax::ast::TypeRole::Typedef {
            base: Some((ts, _)),
            ..
        } => Some(*ts),
        _ => None,
    };
    ref_sym == Some(type_sym)
}

/// Validates and instantiates a `LIKE data-name [(delta)]` entry (`syn_definition/0061`).
///
/// # Arguments
///
/// * `entry` - Source [`DataEntry`] carrying `LIKE`.
/// * `path` - Qualified target data-name path.
/// * `length_delta` - Signed size/digit adjustment (`0` when omitted).
/// * `bad_sub_span` - Span of the first illegal subordinate entry following `LIKE`, if any.
/// * `stack` - Open ancestor stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn handle_like_entry(
    entry: &DataEntry,
    path: &[SymbolId],
    length_delta: i32,
    bad_sub_span: Option<SourceSpan>,
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<DataItemId> {
    let eff_lvl = if let LevelNumber::Hierarchy(lvl) = entry.level {
        let close_to = stack
            .iter()
            .find(|f| f.declared_level >= lvl)
            .map_or(lvl, |f| f.level);
        close_stack_to_level(stack, close_to, &mut out.items, ctx);
        lvl
    } else {
        close_stack_to_level(stack, 1, &mut out.items, ctx);
        77
    };
    validate_same_as_clauses(entry, bad_sub_span, ctx);
    let (&base, quals) = path.split_first()?;
    let Some(ResolvedSymbol::DataItem(tid)) =
        ctx.symtab
            .resolve_symbol(ctx.scope, base, quals, entry.span, ctx.interner, ctx.sink)
    else {
        return None;
    };
    let like_ty = out.items.get(tid.as_u32() as usize).map_or(
        HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        |target_item| {
            adjust_like_hir_type(&target_item.ty, target_item.total_byte_size, length_delta)
        },
    );
    let parent_frame = stack.last().cloned();
    let (redef_target, base_off) = resolve_redefines_and_offset(
        entry,
        eff_lvl,
        parent_frame.as_ref(),
        &out.items,
        &out.dynamic_length_items,
        ctx,
    );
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
        &like_ty,
        (base_off, 1, redef_target),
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
        let end_off =
            base_off.saturating_add(like_ty.static_byte_size_for_target(ctx.dialect.pointer_width));
        if redef_target.is_none() || end_off > top.cursor_offset {
            top.cursor_offset = top.cursor_offset.max(end_off);
        }
    }
    Some(id)
}

/// Computes the elementary [`HirType`] produced by `LIKE target [(delta)]`.
///
/// # Arguments
///
/// * `base_ty` - Target item's [`HirType`].
/// * `target_total_sz` - Target item's total byte size (used when `base_ty` is a `Group`).
/// * `delta` - Signed size/digit adjustment.
#[must_use]
fn adjust_like_hir_type(base_ty: &HirType, target_total_sz: u32, delta: i32) -> HirType {
    let apply_u32 = |n: u32| -> u32 {
        i64::from(n)
            .saturating_add(i64::from(delta))
            .max(1)
            .try_into()
            .unwrap_or(u32::MAX)
    };
    match base_ty {
        HirType::Group { .. } => HirType::Alphanumeric {
            byte_len: apply_u32(target_total_sz.max(1)),
            justified: coblang_hir::JustifiedSpec::Left,
        },
        HirType::Alphanumeric {
            byte_len,
            justified,
        } => HirType::Alphanumeric {
            byte_len: apply_u32(*byte_len),
            justified: *justified,
        },
        HirType::Alphabetic {
            byte_len,
            justified,
        } => HirType::Alphabetic {
            byte_len: apply_u32(*byte_len),
            justified: *justified,
        },
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            blank_zero,
        } => {
            let new_d = u8::try_from(apply_u32(u32::from(digits.get())).min(38)).unwrap_or(38);
            HirType::ZonedDecimal {
                digits: coblang_common::DigitCount::try_new(new_d).unwrap_or(*digits),
                scale: *scale,
                sign: *sign,
                blank_zero: *blank_zero,
            }
        }
        other => other.clone(),
    }
}

/// Scans entries following a `SAME AS` declaration for illegal subordinate hierarchy entries,
/// returning `(first_subordinate_span, next_entry_index)`.
///
/// # Arguments
///
/// * `entries` - Section entry slice.
/// * `idx` - Index of the `SAME AS` entry.
/// * `entry` - The `SAME AS` [`DataEntry`].
#[must_use]
fn consume_same_as_subordinates(
    entries: &[DataEntry],
    idx: usize,
    entry: &DataEntry,
) -> (Option<SourceSpan>, usize) {
    let LevelNumber::Hierarchy(lvl) = entry.level else {
        return (None, idx + 1);
    };
    let mut scan = idx + 1;
    let mut first_sub = None;
    while let Some(next) = entries.get(scan) {
        match next.level {
            LevelNumber::Condition88 | LevelNumber::Constant78 if first_sub.is_some() => {
                scan += 1;
            }
            LevelNumber::Hierarchy(next_lvl) if next_lvl > lvl => {
                first_sub = Some(first_sub.unwrap_or(next.span));
                scan += 1;
            }
            _ => break,
        }
    }
    (first_sub, scan)
}

/// Emits dialect, subordinate-entry, and illegal-combination diagnostics for a `SAME AS` entry.
///
/// # Arguments
///
/// * `entry` - Source [`DataEntry`] carrying `SAME AS`.
/// * `bad_sub_span` - Span of the first illegal subordinate entry following `SAME AS`, if any.
/// * `ctx` - Layout context.
fn validate_same_as_clauses(
    entry: &DataEntry,
    bad_sub_span: Option<SourceSpan>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let default_disp = if ctx.dialect.base_dialect == Dialect::MicroFocus {
        coblang_diag::FeatureDisposition::Unconformable
    } else {
        coblang_diag::FeatureDisposition::Ok
    };
    let same_as_disp = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::SameAsClause)
        .copied()
        .unwrap_or(default_disp);
    if matches!(
        same_as_disp,
        coblang_diag::FeatureDisposition::Error | coblang_diag::FeatureDisposition::Unconformable
    ) && (ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
        || ctx.dialect.base_dialect == Dialect::MicroFocus)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(entry.span),
            String::from("`SAME AS` clause does not conform to active dialect"),
        ));
    }
    if let Some(sub_sp) = bad_sub_span {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(sub_sp),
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
}

/// Validates and instantiates a `SAME AS` entry (`syn_definition/0059`), including cloning subordinate hierarchy items.
///
/// # Arguments
///
/// * `entry` - Source [`DataEntry`] carrying `SAME AS`.
/// * `path` - Qualified target data-name path.
/// * `bad_sub_span` - Span of the first illegal subordinate entry following `SAME AS`, if any.
/// * `stack` - Open ancestor stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn handle_same_as_entry(
    entry: &DataEntry,
    path: &[SymbolId],
    bad_sub_span: Option<SourceSpan>,
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<DataItemId> {
    let eff_lvl = if let LevelNumber::Hierarchy(lvl) = entry.level {
        close_stack_to_level(stack, lvl, &mut out.items, ctx);
        lvl
    } else {
        close_stack_to_level(stack, 1, &mut out.items, ctx);
        77
    };
    validate_same_as_clauses(entry, bad_sub_span, ctx);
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
    if stack.iter().any(|f| f.item_id == tid) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("item may not reference itself in `SAME AS`"),
        ));
        return None;
    }
    let target_ty = out.items.get(tid.as_u32() as usize).map_or(
        HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        |it| it.ty.clone(),
    );
    if entry.level == LevelNumber::Independent77 && matches!(target_ty, HirType::Group { .. }) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("elementary item expected for level `77` `SAME AS`"),
        ));
        return None;
    }
    let parent_frame = stack.last().cloned();
    let (redef_target, base_off) = resolve_redefines_and_offset(
        entry,
        eff_lvl,
        parent_frame.as_ref(),
        &out.items,
        &out.dynamic_length_items,
        ctx,
    );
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
    let mut child_root_quals = Vec::with_capacity(1 + quals_out.len());
    if let DataEntryName::Named(nm) = entry.name {
        child_root_quals.push(nm);
    }
    child_root_quals.extend_from_slice(&quals_out);
    let id = record_data_item(
        entry,
        (parent_frame.as_ref().map(|f| f.item_id), vis),
        &target_ty,
        (base_off, 1, redef_target),
        (
            parent_frame
                .as_ref()
                .map_or_else(Vec::new, |f| f.dims.clone()),
            quals_out,
        ),
        out,
        ctx,
    );
    clone_same_as_descendants(id, tid, child_root_quals, vis, out, ctx);
    if let Some(top) = stack.last_mut() {
        let end_off = base_off
            .saturating_add(target_ty.static_byte_size_for_target(ctx.dialect.pointer_width));
        if redef_target.is_none() || end_off > top.cursor_offset {
            top.cursor_offset = top.cursor_offset.max(end_off);
        }
    }
    Some(id)
}

/// Clones any subordinate hierarchy descendants of `target_id` under `same_id` so qualified member references resolve.
///
/// # Arguments
///
/// * `same_id` - Newly allocated `SAME AS` group [`DataItemId`].
/// * `target_id` - Referenced source [`DataItemId`].
/// * `root_quals` - Qualifier chain for direct children of `same_id`.
/// * `vis` - Effective [`GlobalVisibility`] of `same_id`.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn clone_same_as_descendants(
    same_id: DataItemId,
    target_id: DataItemId,
    root_quals: Vec<SymbolId>,
    vis: GlobalVisibility,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let target_meta = out.items.get(target_id.as_u32() as usize).map(|it| {
        (
            it.children.is_empty(),
            it.byte_offset.as_u32(),
            it.dimensions.len(),
        )
    });
    let same_meta = out.items.get(same_id.as_u32() as usize).map(|it| {
        (
            it.byte_offset.as_u32(),
            it.dimensions.clone(),
            it.section,
            it.span,
        )
    });
    let Some((
        (false, src_base_off, src_parent_dims),
        (dst_base_off, dst_parent_dims, dst_section, dst_span),
    )) = target_meta.zip(same_meta)
    else {
        return;
    };

    let mut id_map = std::collections::BTreeMap::new();
    let _ignored = id_map.insert(target_id, same_id);
    let mut work = vec![(target_id, same_id, root_quals)];

    while let Some((src_pid, dst_pid, dst_quals)) = work.pop() {
        let src_children = out
            .items
            .get(src_pid.as_u32() as usize)
            .map_or_else(Vec::new, |it| it.children.clone());
        let mut next_frames = Vec::new();
        for src_cid in src_children {
            out.items
                .get(src_cid.as_u32() as usize)
                .cloned()
                .into_iter()
                .for_each(|src_child| {
                    let new_id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
                    let _ignored = id_map.insert(src_cid, new_id);
                    let rel_off = src_child.byte_offset.as_u32().saturating_sub(src_base_off);
                    let mut new_dims = dst_parent_dims.clone();
                    new_dims.extend_from_slice(
                        src_child.dimensions.get(src_parent_dims..).unwrap_or(&[]),
                    );
                    let new_redef = src_child
                        .redefines
                        .and_then(|old_r| id_map.get(&old_r).copied());
                    out.items
                        .get_mut(dst_pid.as_u32() as usize)
                        .into_iter()
                        .for_each(|p_slot| p_slot.children.push(new_id));
                    if let Some(ch_sym) = src_child.name {
                        ctx.symtab.insert_symbol(
                            ctx.scope,
                            ch_sym,
                            SymbolCandidate {
                                target: ResolvedSymbol::DataItem(new_id),
                                qualifiers: dst_quals.clone(),
                                visibility: vis,
                            },
                        );
                    }
                    let has_grand = !src_child.children.is_empty();
                    let child_name = src_child.name;
                    out.items.push(HirDataItem {
                        id: new_id,
                        scope: ctx.scope,
                        name: child_name,
                        level: src_child.level,
                        parent: Some(dst_pid),
                        children: Vec::new(),
                        section: dst_section,
                        ty: src_child.ty,
                        byte_offset: ByteOffset::new(dst_base_off.saturating_add(rel_off)),
                        total_byte_size: src_child.total_byte_size,
                        dimensions: new_dims,
                        redefines: new_redef,
                        strong_typedef: src_child.strong_typedef,
                        initial_value: src_child.initial_value,
                        span: dst_span,
                    });
                    if has_grand {
                        let mut child_quals = Vec::with_capacity(1 + dst_quals.len());
                        if let Some(nm) = child_name {
                            child_quals.push(nm);
                        }
                        child_quals.extend_from_slice(&dst_quals);
                        next_frames.push((src_cid, new_id, child_quals));
                    }
                });
        }
        for frame in next_frames.into_iter().rev() {
            work.push(frame);
        }
    }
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
    let parent_from_typedef = entries.get(idx).is_some_and(|e| {
        e.clause_counts.typedef_origin
            != coblang_syntax::ast::data_div::TypedefExpansionOrigin::SourceEntry
    });
    let mut sub_stack: Vec<(u8, Option<UsageKind>, SyncAlignment)> =
        vec![(group_lvl, init_usage, init_sync)];
    let mut max_align = 1_u32;
    let mut scan = idx + 1;
    while let Some(ch) = entries.get(scan) {
        if parent_from_typedef
            && ch.clause_counts.typedef_origin
                != coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild
        {
            break;
        }
        match ch.level {
            LevelNumber::Condition88 | LevelNumber::Constant78 => {
                scan += 1;
            }
            LevelNumber::Hierarchy(cl) if cl > group_lvl => {
                while sub_stack.last().is_some_and(|&(pl, _, _)| pl >= cl) {
                    let _ignored = sub_stack.pop();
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
                    let ty = compile_elementary_type_with_cobol60(
                        &clauses,
                        ch.flags.cobol60.as_deref(),
                        ctx.dialect,
                        &mut dummy_sink,
                    );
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
        .get(&coblang_diag::FeatureRuleKey::RelaxLevelHierarchy)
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
    if sn_role == coblang_syntax::ast::SpecialNamesDataRole::CrtStatus {
        let item_name = match entry.name {
            DataEntryName::Named(sym) => ctx.interner.resolve_original(sym).ok(),
            DataEntryName::Filler => None,
        };
        let _ignored = out.items.get(id.as_u32() as usize).map(|item| {
            validate_crt_status_item_type_named(item_name, &item.ty, entry.span, ctx.sink);
        });
    }
    out.special_names_role_items.push((sn_role, id));
}

/// Validates a `CRT STATUS` item type with an optional item identifier prefix (`syn_misc/0025`).
///
/// # Arguments
///
/// * `item_name` - Optional original identifier of the `CRT STATUS` item.
/// * `ty` - Solved [`HirType`] of the `CRT STATUS` item.
/// * `span` - Diagnostic span.
/// * `sink` - Diagnostic sink.
pub(crate) fn validate_crt_status_item_type_named(
    item_name: Option<&str>,
    ty: &HirType,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let prefix = item_name.map_or_else(String::new, |nm| format!("'{nm}' "));
    match ty {
        HirType::ZonedDecimal { digits, .. }
        | HirType::PackedDecimal { digits, .. }
        | HirType::BinaryInt { digits, .. } => {
            if digits.get() < 4 {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(span),
                    format!("{prefix}numeric CRT STATUS must have at least 4 digits"),
                ));
            }
        }
        HirType::Alphanumeric { byte_len, .. } | HirType::AlphanumericEdited { byte_len, .. } => {
            if !(3..=4).contains(byte_len) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(span),
                    format!("{prefix}CRT STATUS must be 3 or 4 characters long"),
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
                    format!("{prefix}CRT STATUS must be 3 or 4 characters long"),
                ));
            }
        }
        _ => {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("{prefix}CRT STATUS item must be alphanumeric or numeric"),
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
/// * `parent_state` - Whether an ancestor group frame is currently open.
/// * `ctx` - Section layout context.
fn validate_entry_pre_checks(
    entry: &DataEntry,
    lvl: u8,
    parent_state: HierarchyParentState,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if matches!(parent_state, HierarchyParentState::RootLevel)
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

/// Classifies `REDEFINES` and `OCCURS DEPENDING ON` nesting state for `entry`, diagnosing variable-length elementary `REDEFINES`.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `entry_kind` - Group vs elementary entry kind.
/// * `redef_target` - Resolved `REDEFINES` target, if any.
/// * `parent_frame` - Enclosing group frame, if any.
/// * `ctx` - Section layout context.
fn classify_redefines_and_odo_nesting(
    entry: &DataEntry,
    entry_kind: EntryKind,
    redef_target: Option<DataItemId>,
    parent_frame: Option<&AncestorFrame>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> (RedefinesNesting, OwnOdoPresence, OdoNesting) {
    let under_redef = if redef_target.is_some()
        || parent_frame
            .is_some_and(|f| matches!(f.redefines_nesting, RedefinesNesting::UnderRedefines))
    {
        RedefinesNesting::UnderRedefines
    } else {
        RedefinesNesting::Direct
    };
    let own_odo = if entry
        .occurs
        .as_ref()
        .is_some_and(|o| o.depending_on.is_some())
    {
        OwnOdoPresence::Present
    } else {
        OwnOdoPresence::Absent
    };
    if redef_target.is_some()
        && matches!(own_odo, OwnOdoPresence::Present)
        && matches!(entry_kind, EntryKind::Elementary)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`REDEFINES` item cannot have variable length (`OCCURS DEPENDING ON`)"),
        ));
    }
    let under_odo = if matches!(own_odo, OwnOdoPresence::Present)
        || parent_frame.is_some_and(|f| matches!(f.odo_nesting, OdoNesting::UnderOdo))
    {
        OdoNesting::UnderOdo
    } else {
        OdoNesting::FixedBounds
    };
    (under_redef, own_odo, under_odo)
}

/// Instantiates a `01`..`49` or `77` [`HirDataItem`], computing offsets, `REDEFINES`, `OCCURS`, and `VALUE` checks.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `lvl_shape` - `(lvl, entry_kind, occurs_sync_align)` tuple.
/// * `stack` - Open ancestor group stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Section layout context.
fn instantiate_hierarchy_or_77(
    entry: &DataEntry,
    lvl_shape: (u8, EntryKind, u32),
    stack: &mut Vec<AncestorFrame>,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> (DataItemId, GlobalVisibility) {
    let (lvl, entry_kind, occurs_sync_align) = lvl_shape;
    let is_group = matches!(entry_kind, EntryKind::Group);
    check_odo_variably_located_sibling(entry, stack.last_mut(), ctx);
    let parent_frame = stack.last().cloned();
    let (inherited_usage, inherited_sign, inherited_sync, visibility) =
        resolve_inherited_entry_attrs(entry, parent_frame.as_ref(), ctx.inherited_global);
    let parent_state = if parent_frame.is_some() {
        HierarchyParentState::HasEnclosingGroup
    } else {
        HierarchyParentState::RootLevel
    };
    validate_entry_pre_checks(entry, lvl, parent_state, ctx);

    let (redef_target, base_offset) = resolve_redefines_and_offset(
        entry,
        lvl,
        parent_frame.as_ref(),
        &out.items,
        &out.dynamic_length_items,
        ctx,
    );
    let (under_redef, own_odo, under_odo) = classify_redefines_and_odo_nesting(
        entry,
        entry_kind,
        redef_target,
        parent_frame.as_ref(),
        ctx,
    );
    check_strong_item_under_redefines(entry, under_redef, ctx.sink);

    validate_occurs_rules(entry, lvl, entry_kind, parent_frame.as_ref(), ctx);
    let ty = resolve_checked_entry_type(
        entry,
        (entry_kind, own_odo),
        (
            inherited_usage.as_ref(),
            inherited_sign,
            parent_frame
                .as_ref()
                .and_then(|f| f.explicit_group_usage.as_ref()),
        ),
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
    let (mut dims, occurs_mult) = compute_entry_dims(
        entry,
        ty.static_byte_size_for_target(ctx.dialect.pointer_width),
        parent_frame.as_ref(),
    );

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
            ValueClauseScope {
                kind: entry_kind,
                redefines: under_redef,
                odo: under_odo,
            },
            ctx,
        );
    }

    push_group_frame_or_finalize_elementary(
        entry,
        (item_id, lvl, entry_kind, redef_target),
        (&ty, aligned_offset, occurs_mult, dims),
        (
            inherited_usage,
            inherited_sign,
            inherited_sync,
            occurs_sync_align,
            visibility,
        ),
        (under_redef, under_odo, own_odo),
        (stack, out),
        ctx,
    );

    (item_id, visibility)
}

/// Rejects `STRONG`-typed items declared subordinate to a `REDEFINES` group entry.
///
/// # Arguments
///
/// * `entry` - Parsed [`DataEntry`].
/// * `under_redef` - Enclosing [`RedefinesNesting`] classification.
/// * `sink` - Diagnostic sink.
fn check_strong_item_under_redefines(
    entry: &DataEntry,
    under_redef: RedefinesNesting,
    sink: &mut DiagnosticSink,
) {
    if matches!(under_redef, RedefinesNesting::UnderRedefines)
        && entry.redefines.is_none()
        && entry.clause_counts.instantiated_strong_type.is_some()
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("`STRONG` typed item cannot appear subordinate to a `REDEFINES` entry"),
        ));
    }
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
    let _ignored = dims
        .last_mut()
        .map(|last_dim| last_dim.indexed_by.clone_from(&indexed_by));
    let _ignored = out
        .items
        .get_mut(item_id.as_u32() as usize)
        .and_then(|it| it.dimensions.last_mut())
        .map(|last_dim| last_dim.indexed_by = indexed_by);
}

/// Pushes an [`AncestorFrame`] for a group item or finalizes offsets/REDEFINES for an elementary item.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `identity` - `(item_id, lvl, entry_kind, redef_target)` tuple.
/// * `sizing` - `(ty, aligned_offset, occurs_mult, dims)` tuple.
/// * `attrs` - `(inherited_usage, inherited_sign, inherited_sync, occurs_sync_align, visibility)` tuple.
/// * `flags` - `(under_redef, under_odo, own_odo)` tuple.
/// * `state` - `(stack, out)` mutable layout accumulators.
/// * `ctx` - Layout context.
fn push_group_frame_or_finalize_elementary(
    entry: &DataEntry,
    identity: (DataItemId, u8, EntryKind, Option<DataItemId>),
    sizing: (&HirType, u32, u32, Vec<HirOccursDim>),
    attrs: (
        Option<UsageKind>,
        Option<coblang_syntax::ast::SignClause>,
        SyncAlignment,
        u32,
        GlobalVisibility,
    ),
    flags: (RedefinesNesting, OdoNesting, OwnOdoPresence),
    state: (&mut Vec<AncestorFrame>, &mut SolvedDataLayout),
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (item_id, lvl, entry_kind, redef_target) = identity;
    let (ty, aligned_offset, occurs_mult, dims) = sizing;
    let (inherited_usage, inherited_sign, inherited_sync, occurs_sync_align, visibility) = attrs;
    let (under_redef, under_odo, own_odo) = flags;
    let (stack, out) = state;
    match entry_kind {
        EntryKind::Group => {
            let group_value_len_check = entry.value.as_ref().and_then(|vc| {
                vc.values.first().and_then(|vr| match &vr.low {
                    ValueAtom::String { bytes, .. } => Some((vr.span, bytes.len())),
                    _ => None,
                })
            });
            let explicit_group_usage = entry.usage.as_ref().map_or_else(
                || stack.last().and_then(|f| f.explicit_group_usage.clone()),
                |u| {
                    let own_sym = match entry.name {
                        DataEntryName::Named(s) => Some(s),
                        DataEntryName::Filler => None,
                    };
                    Some((own_sym, u.clone()))
                },
            );
            stack.push(AncestorFrame {
                level: lvl,
                declared_level: if entry.clause_counts.orig_hierarchy_level > 0 {
                    entry.clause_counts.orig_hierarchy_level
                } else {
                    entry.level.as_u8()
                },
                item_id,
                name: match entry.name {
                    DataEntryName::Named(s) => Some(s),
                    DataEntryName::Filler => None,
                },
                usage: inherited_usage,
                explicit_group_usage,
                sign: inherited_sign,
                sync: inherited_sync,
                occurs_sync_align,
                visibility,
                redefines_nesting: under_redef,
                odo_nesting: under_odo,
                dims,
                start_offset: aligned_offset,
                cursor_offset: aligned_offset,
                own_odo,
                own_occurs_span: entry.occurs.as_ref().map(|o| o.span),
                group_value_len_check,
                variable_child_state: VariableChildState::StaticSoFar,
            });
        }
        EntryKind::Elementary => {
            let odo_anchor = entry.occurs.as_ref().map_or(entry.span, |o| o.span);
            finalize_elementary_entry_in_stack(
                (redef_target, lvl, entry.span, odo_anchor),
                (ty, aligned_offset, occurs_mult, own_odo),
                stack,
                out,
                ctx,
            );
        }
    }
}

/// Applies `REDEFINES` size checks and updates the enclosing group's cursor/ODO state for an elementary item.
///
/// # Arguments
///
/// * `redef_meta` - `(redef_target, lvl, span, odo_anchor)` tuple.
/// * `sizing` - `(ty, aligned_offset, occurs_mult, own_odo)` tuple.
/// * `stack` - Active ancestor group stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn finalize_elementary_entry_in_stack(
    redef_meta: (Option<DataItemId>, u8, SourceSpan, SourceSpan),
    sizing: (&HirType, u32, u32, OwnOdoPresence),
    stack: &mut [AncestorFrame],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (redef_target, lvl, span, odo_anchor) = redef_meta;
    let (ty, aligned_offset, occurs_mult, own_odo) = sizing;
    if ctx.dialect.pointer_width == coblang_common::PointerByteWidth::Bytes8 {
        maybe_upgrade_ibm_comp_redefined_by_pointer(
            redef_target,
            ty,
            &mut out.items,
            ctx.dialect.base_dialect,
        );
    }
    let total_sz = ty
        .static_byte_size_for_target(ctx.dialect.pointer_width)
        .saturating_mul(occurs_mult);
    check_redefines_size(redef_target, lvl, total_sz, span, &out.items, ctx);
    if let Some(top) = stack.last_mut() {
        let end_off = aligned_offset.saturating_add(total_sz);
        if redef_target.is_none() || end_off > top.cursor_offset {
            top.cursor_offset = top.cursor_offset.max(end_off);
        }
        if matches!(own_odo, OwnOdoPresence::Present) {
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

/// Returns the canonical diagnostic `USAGE` name used in group-usage conflict messages (`syn_misc/0128`).
///
/// # Arguments
///
/// * `u` - Candidate [`UsageKind`].
#[must_use]
const fn canonical_group_usage_label(u: &UsageKind) -> &'static str {
    match u {
        UsageKind::Display => "DISPLAY",
        UsageKind::Display1 => "DISPLAY-1",
        UsageKind::Binary => "COMP",
        UsageKind::Comp5 => "COMP-5",
        UsageKind::PackedDecimal => "COMP-3",
        UsageKind::Comp6 => "COMP-6",
        UsageKind::CompX => "COMP-X",
        UsageKind::CompN => "COMP-N",
        UsageKind::FloatShort => "COMP-1",
        UsageKind::FloatLong => "COMP-2",
        UsageKind::FloatExtended => "FLOAT-EXTENDED",
        UsageKind::FloatDecimal16 => "FLOAT-DECIMAL-16",
        UsageKind::FloatDecimal34 => "FLOAT-DECIMAL-34",
        UsageKind::Pointer => "POINTER",
        UsageKind::ProgramPointer => "PROGRAM-POINTER",
        UsageKind::FunctionPointer => "FUNCTION-POINTER",
        UsageKind::AsyncHandle => "ASYNC-HANDLE",
        UsageKind::Index => "INDEX",
        UsageKind::National => "NATIONAL",
        UsageKind::Utf8 => "UTF-8",
        UsageKind::Bit => "BIT",
        UsageKind::ObjectReference(_) => "OBJECT REFERENCE",
        UsageKind::BinaryCharSigned | UsageKind::BinaryCharUnsigned => "BINARY-CHAR",
        UsageKind::BinaryShortSigned | UsageKind::BinaryShortUnsigned => "BINARY-SHORT",
        UsageKind::BinaryLongSigned | UsageKind::BinaryLongUnsigned => "BINARY-LONG",
        UsageKind::BinaryDoubleSigned | UsageKind::BinaryDoubleUnsigned => "BINARY-DOUBLE",
        UsageKind::BinaryCLongSigned | UsageKind::BinaryCLongUnsigned => "BINARY-C-LONG",
    }
}

/// Returns `true` when `u` is a pictureless `USAGE` that cannot be combined with any `PICTURE` clause.
///
/// # Arguments
///
/// * `u` - Candidate [`UsageKind`].
#[must_use]
const fn usage_forbids_picture(u: &UsageKind) -> bool {
    !matches!(
        u,
        UsageKind::Display
            | UsageKind::Display1
            | UsageKind::Binary
            | UsageKind::Comp5
            | UsageKind::PackedDecimal
            | UsageKind::Comp6
            | UsageKind::CompX
            | UsageKind::CompN
            | UsageKind::National
            | UsageKind::Utf8
            | UsageKind::Bit
    )
}

/// Validates explicit group `USAGE` inheritance against child `USAGE` and `PICTURE` clauses (`syn_misc/0128`).
///
/// Returns `true` when an incompatible `PICTURE` under a pictureless group `USAGE` has already been diagnosed
/// and `compile_elementary_type` should be skipped to avoid duplicate diagnostics.
///
/// # Arguments
///
/// * `entry` - Child [`DataEntry`].
/// * `entry_kind` - Group vs elementary arity.
/// * `group_usage` - Optional `(group_sym, group_usage)` inherited from an ancestor group.
/// * `ctx` - Layout context.
fn validate_group_usage_compatibility(
    entry: &DataEntry,
    entry_kind: EntryKind,
    group_usage: Option<&(Option<SymbolId>, UsageKind)>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> bool {
    let Some((grp_sym_opt, grp_u)) = group_usage else {
        return false;
    };
    let grp_lbl = grp_sym_opt
        .and_then(|s| ctx.interner.resolve_original(s).ok())
        .unwrap_or("FILLER")
        .to_owned();
    let child_lbl = match entry.name {
        DataEntryName::Named(s) => ctx.interner.resolve_original(s).unwrap_or("FILLER"),
        DataEntryName::Filler => "FILLER",
    }
    .to_owned();
    let grp_u_lbl = canonical_group_usage_label(grp_u);
    if let Some(child_u) = &entry.usage {
        let child_u_lbl = canonical_group_usage_label(child_u);
        if grp_u_lbl != child_u_lbl {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                format!(
                    "{grp_lbl} USAGE {grp_u_lbl} incompatible with {child_lbl} USAGE {child_u_lbl}"
                ),
            ));
        }
        return false;
    }
    if matches!(entry_kind, EntryKind::Elementary)
        && let Some((pic_sym, pic_sp)) = entry.picture
        && usage_forbids_picture(grp_u)
    {
        let orig = ctx
            .interner
            .resolve_original(pic_sym)
            .unwrap_or("")
            .to_owned();
        let sub = substitute_picture_const_repetitions(&orig, pic_sp, ctx);
        let suffix = if is_pure_char_picture(&sub) {
            "USAGE DISPLAY"
        } else {
            "PICTURE"
        };
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pic_sp),
            format!("{grp_lbl} USAGE {grp_u_lbl} incompatible with {child_lbl} {suffix}"),
        ));
        return true;
    }
    false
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

/// Inherited group `USAGE`, `SIGN`, and `(group_sym, group_usage)` tuple passed to [`resolve_checked_entry_type`].
type InheritedEntryUsage<'a> = (
    Option<&'a UsageKind>,
    Option<coblang_syntax::ast::SignClause>,
    Option<&'a (Option<SymbolId>, UsageKind)>,
);

/// Validates group `USAGE` compatibility and computes the initial [`HirType`] for `entry`.
///
/// # Arguments
///
/// * `entry` - AST data entry.
/// * `shape` - `(entry_kind, own_odo)` pair.
/// * `inherited` - `(inherited_usage, inherited_sign, group_usage)` tuple.
/// * `ctx` - Layout context.
fn resolve_checked_entry_type(
    entry: &DataEntry,
    shape: (EntryKind, OwnOdoPresence),
    inherited: InheritedEntryUsage<'_>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirType {
    let (entry_kind, _own_odo) = shape;
    let (inherited_usage, inherited_sign, group_usage) = inherited;
    if validate_group_usage_compatibility(entry, entry_kind, group_usage, ctx) {
        HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        }
    } else {
        build_entry_hir_type(entry, entry_kind, inherited_usage, inherited_sign, ctx)
    }
}

/// Emits `PICTURE clause required for '...'` and returns a 1-byte alphanumeric fallback type (`syn_misc/0128`).
///
/// # Arguments
///
/// * `entry` - Pictureless elementary [`DataEntry`].
/// * `ctx` - Layout context.
fn emit_missing_picture_fallback(entry: &DataEntry, ctx: &mut SectionLayoutCtx<'_>) -> HirType {
    let child_lbl = match entry.name {
        DataEntryName::Named(s) => ctx.interner.resolve_original(s).unwrap_or("FILLER"),
        DataEntryName::Filler => "FILLER",
    }
    .to_owned();
    ctx.sink.emit(Diagnostic::error(
        DiagnosticCode::E0006InvalidPicture,
        Some(entry.span),
        format!("PICTURE clause required for '{child_lbl}'"),
    ));
    HirType::Alphanumeric {
        byte_len: 1,
        justified: coblang_hir::JustifiedSpec::Left,
    }
}

/// Computes the initial [`HirType`] for a group or elementary [`DataEntry`].
///
/// # Arguments
///
/// * `entry` - AST entry.
/// * `entry_kind` - Group vs elementary arity.
/// * `inherited_usage` - Effective `USAGE` clause.
/// * `inherited_sign` - Effective `SIGN` clause inherited from enclosing groups.
/// * `ctx` - Layout context.
fn build_entry_hir_type(
    entry: &DataEntry,
    entry_kind: EntryKind,
    inherited_usage: Option<&UsageKind>,
    inherited_sign: Option<coblang_syntax::ast::SignClause>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirType {
    if matches!(entry_kind, EntryKind::Group) {
        if let Some((_, pic_sp)) = entry.picture {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(pic_sp),
                String::from("group item cannot have a `PICTURE` clause"),
            ));
        }
        HirType::Group {
            static_byte_len: 0,
            odo_presence: DynamicOdoPresence::StaticSize,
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
        if entry.picture.is_none()
            && entry.flags.cobol60.is_none()
            && entry.flags.residency != ResidencyKind::CompileTimeConstant
            && inherited_usage.is_none_or(|u| matches!(u, UsageKind::Display))
        {
            return emit_missing_picture_fallback(entry, ctx);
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
        finalize_elementary_hir_type(entry, &clauses, inherited_sign, ctx)
    }
}

/// Compiles `clauses` (honoring ISO-2023 `BYTE-LENGTH`), checks implicit `PIC N`/`U` conformance, and applies inherited `SIGN`.
///
/// # Arguments
///
/// * `entry` - Parsed [`DataEntry`].
/// * `clauses` - Assembled [`ElementaryClauses`].
/// * `inherited_sign` - Optional inherited `SIGN` clause.
/// * `ctx` - Active layout context.
fn finalize_elementary_hir_type(
    entry: &DataEntry,
    clauses: &ElementaryClauses<'_>,
    inherited_sign: Option<coblang_syntax::ast::SignClause>,
    ctx: &mut SectionLayoutCtx<'_>,
) -> HirType {
    let mut ty = if let Some((bl, bl_sp)) = entry.flags.utf8_byte_length {
        if clauses.usage != Some(&UsageKind::Utf8)
            && !clauses
                .raw_pic
                .is_some_and(|(ps, _)| ps.bytes().any(|b| b.eq_ignore_ascii_case(&b'U')))
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(bl_sp),
                String::from("`BYTE-LENGTH` clause requires `USAGE UTF-8`"),
            ));
        }
        HirType::Utf8 {
            byte_len: bl.max(1),
        }
    } else {
        compile_elementary_type_with_cobol60(
            clauses,
            entry.flags.cobol60.as_deref(),
            ctx.dialect,
            ctx.sink,
        )
    };
    if entry.usage.is_none() {
        check_implicit_pic_era_conformance(&ty, entry.span, ctx);
    }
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

/// Validates standard-era conformance for implicit `PIC N` (`national-usage`) and `PIC U` (`utf8-usage`) items.
///
/// # Arguments
///
/// * `ty` - Compiled elementary [`HirType`].
/// * `span` - Entry source span.
/// * `ctx` - Active layout context.
fn check_implicit_pic_era_conformance(
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match ty {
        HirType::National { .. }
            if ctx
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::NationalUsage)
                .copied()
                == Some(coblang_diag::FeatureDisposition::Unconformable) =>
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "PIC N national item does not conform to {}",
                    ctx.dialect.base_dialect.display_label()
                ),
            ));
        }
        HirType::Utf8 { .. } | HirType::Utf8Chars { .. }
            if ctx
                .dialect
                .feature_rules
                .get(&coblang_diag::FeatureRuleKey::Utf8Usage)
                .copied()
                == Some(coblang_diag::FeatureDisposition::Unconformable) =>
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(span),
                format!(
                    "PIC U UTF-8 item does not conform to {}",
                    ctx.dialect.base_dialect.display_label()
                ),
            ));
        }
        _ => {}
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
    let mult = entry.occurs.as_ref().map_or(1, |occ| {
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
    });
    (dims, mult)
}

/// Symbol, hierarchy, and visibility metadata for registering a named data item.
struct DataSymbolRegistration<'a> {
    /// Item symbol.
    sym: SymbolId,
    /// Allocated [`DataItemId`].
    item_id: DataItemId,
    /// Optional parent group [`DataItemId`].
    parent_id: Option<DataItemId>,
    /// Ancestor qualifier chain.
    qualifiers: &'a [SymbolId],
    /// Effective `GLOBAL` visibility.
    visibility: GlobalVisibility,
    /// Entry span.
    span: SourceSpan,
}

/// Checks `-Wredefinition` and `TALLY`/custom-register rules when registering a named data item.
///
/// # Arguments
///
/// * `reg` - Symbol, hierarchy, and visibility metadata.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn check_and_register_data_symbol(
    reg: &DataSymbolRegistration<'_>,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let DataSymbolRegistration {
        sym,
        item_id,
        parent_id,
        qualifiers,
        visibility,
        span,
    } = *reg;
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
            &DataSymbolRegistration {
                sym,
                item_id,
                parent_id,
                qualifiers: &qualifiers,
                visibility,
                span: entry.span,
            },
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
        .and_then(|vr| encode_item_initial_value(&vr.low, vr.span, ty, ctx));
    record_table_init_values(entry, item_id, out, ctx);
    let parent_sec = parent_id
        .and_then(|pid| out.items.get(pid.as_u32() as usize))
        .map(|p| p.section);
    let eff_section = resolve_effective_item_section(entry, item_name, parent_sec, ctx);
    if matches!(
        eff_section,
        HirStorageSection::ExternalWorkingStorage { .. }
    ) && entry.value.is_some()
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
        if entry.flags.length_mode == coblang_syntax::ast::LengthVariability::AnyNumeric {
            validate_any_numeric_picture(entry.span, ty, item_name, ctx.interner, ctx.sink);
        } else {
            validate_any_length_picture(entry, ty, item_name, ctx);
        }
        out.dynamic_length_items.insert(item_id);
    }
    record_object_ref_modifiers(entry, item_id, ty, out, ctx);
    record_function_pointer_meta(entry, item_id, parent_id, out);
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
        total_byte_size: ty
            .static_byte_size_for_target(ctx.dialect.pointer_width)
            .saturating_mul(occurs_mult),
        dimensions: dims,
        redefines: redef_target,
        strong_typedef: entry.clause_counts.instantiated_strong_type,
        initial_value,
        span: entry.span,
    });
    item_id
}

/// Records `USAGE OBJECT REFERENCE` modifiers (`FACTORY OF`, `ONLY`) on `item_id` and diagnoses `ONLY` without a class-name.
///
/// # Arguments
///
/// * `entry` - Parsed [`DataEntry`].
/// * `item_id` - Allocated [`DataItemId`].
/// * `ty` - Solved [`HirType`].
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn record_object_ref_modifiers(
    entry: &DataEntry,
    item_id: DataItemId,
    ty: &HirType,
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if let HirType::ObjectRef { class_sym } = ty {
        if class_sym.is_none()
            && let Some(only_sp) = entry.flags.obj_ref_modifiers.explicit_only_span
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(only_sp),
                String::from("`OBJECT REFERENCE ONLY` requires an explicit class-name"),
            ));
        }
        let _ignored = out
            .obj_ref_modifiers
            .insert(item_id, entry.flags.obj_ref_modifiers);
    }
}

/// Records ISO-2014 `USAGE FUNCTION-POINTER` membership and optional function prototype binding on `item_id`.
///
/// # Arguments
///
/// * `entry` - Parsed [`DataEntry`].
/// * `item_id` - Allocated [`DataItemId`].
/// * `parent_id` - Optional parent group [`DataItemId`].
/// * `out` - Output [`SolvedDataLayout`].
fn record_function_pointer_meta(
    entry: &DataEntry,
    item_id: DataItemId,
    parent_id: Option<DataItemId>,
    out: &mut SolvedDataLayout,
) {
    if entry.usage == Some(UsageKind::AsyncHandle)
        || parent_id.is_some_and(|pid| out.async_handle_items.contains(&pid))
    {
        let _ignored = out.async_handle_items.insert(item_id);
    }
    if entry.usage == Some(UsageKind::FunctionPointer)
        || parent_id.is_some_and(|pid| out.fn_ptr_items.contains(&pid))
    {
        let _ignored = out.fn_ptr_items.insert(item_id);
        if let Some(psym) = entry
            .flags
            .fn_ptr_prototype
            .or_else(|| parent_id.and_then(|pid| out.fn_ptr_prototypes.get(&pid).copied()))
        {
            let _ignored = out.fn_ptr_prototypes.insert(item_id, psym);
        }
    }
}

/// Encodes a Data Division `VALUE` [`ValueAtom`] into a [`HirConstValue`] tailored to `ty`
/// (handling HP3000 `%octal` numeric vs `NUL`-padded character semantics and ISO-2002 `PIC 1(n)` left-aligned bits).
///
/// # Arguments
///
/// * `atom` - Parsed [`ValueAtom`].
/// * `val_span` - Source span of `atom`.
/// * `ty` - Resolved target [`HirType`].
/// * `ctx` - Active [`SectionLayoutCtx`].
fn encode_item_initial_value(
    atom: &ValueAtom,
    val_span: SourceSpan,
    ty: &HirType,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<HirConstValue> {
    if let (
        HirType::Bit { bit_len },
        ValueAtom::String {
            bytes,
            prefix:
                prefix @ (coblang_syntax::StringPrefix::BitB | coblang_syntax::StringPrefix::BitHexBX),
        },
    ) = (ty, atom)
    {
        let mut bits = crate::lower_hir::unpack_bit_literal_chars(bytes, *prefix, val_span);
        let n = (*bit_len as usize).max(1);
        bits.resize(n, b'0');
        return Some(HirConstValue::Bytes(
            crate::lower_hir::pack_bit_chars_to_bytes(&bits),
        ));
    }
    if let ValueAtom::String {
        bytes,
        prefix: coblang_syntax::StringPrefix::HpOctal,
    } = atom
    {
        if matches!(
            ty,
            HirType::BinaryInt { .. }
                | HirType::PackedDecimal { .. }
                | HirType::FloatBinary { .. }
                | HirType::FloatDecimal { .. }
        ) {
            let num = crate::m17_charset::hp_octal_bytes_to_u128(bytes);
            let sym = ctx.interner.intern(&num.to_string()).ok()?;
            return Some(HirConstValue::Decimal {
                text: sym,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            });
        }
        if matches!(ty, HirType::Alphanumeric { .. } | HirType::Group { .. }) {
            let cap = ty.static_byte_size_for_target(ctx.dialect.pointer_width) as usize;
            let mut padded = bytes.clone();
            if padded.len() < cap {
                padded.resize(cap, 0x00);
            }
            return Some(HirConstValue::Bytes(padded));
        }
        return Some(HirConstValue::Bytes(bytes.clone()));
    }
    crate::m17_charset::atom_to_hir_const_m17(atom, ctx.scope, ctx.symtab, ctx.dialect)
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
    let vr = entry.value.as_ref().and_then(|vc| vc.values.first())?;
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
    ctx: &SectionLayoutCtx<'_>,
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
        let elem_odo_presence = if closed.variable_child_state.is_variable() {
            DynamicOdoPresence::HasDynamicOdo
        } else {
            DynamicOdoPresence::StaticSize
        };
        let odo_presence = if closed.variable_child_state.is_variable()
            || matches!(closed.own_odo, OwnOdoPresence::Present)
        {
            DynamicOdoPresence::HasDynamicOdo
        } else {
            DynamicOdoPresence::StaticSize
        };
        let child_odo_span = match closed.variable_child_state {
            VariableChildState::SeenVariableChild(sp) => Some(sp),
            VariableChildState::StaticSoFar | VariableChildState::DiagnosedVariableChild => {
                closed.own_occurs_span
            }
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
                odo_presence: elem_odo_presence,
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
                if odo_presence == DynamicOdoPresence::HasDynamicOdo
                    && let Some(odo_sp) = child_odo_span
                {
                    parent_top.variable_child_state =
                        parent_top.variable_child_state.record_odo(odo_sp);
                }
            }
        });
        validate_closed_group_constraints(&closed, odo_presence, redef_check, items, ctx);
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
/// * `odo_presence` - Whether the group or any descendant has dynamic `ODO`.
/// * `redef_check` - Optional `(redef_target, lvl, total_sz, grp_span)` tuple.
/// * `items` - Program `HirDataItem` arena.
/// * `ctx` - Layout context.
fn validate_closed_group_constraints(
    closed: &AncestorFrame,
    odo_presence: DynamicOdoPresence,
    redef_check: Option<(Option<DataItemId>, u8, u32, SourceSpan)>,
    items: &[HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let diagnose_parent_occurs = matches!(closed.own_odo, OwnOdoPresence::Present)
        || ctx.dialect.odo_slide == coblang_diag::OdoSlidePolicy::FixedMaxOffsets;
    if let Some(occ_sp) = closed.own_occurs_span
        && closed.variable_child_state.is_variable()
        && ctx.dialect.complex_odo == OdoComplexity::SimpleIsoOnly
        && diagnose_parent_occurs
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
        if odo_presence == DynamicOdoPresence::HasDynamicOdo {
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
    if subtree_contains_strong_typedef(target_item.id, items) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("cannot `REDEFINES` a `STRONG` typed item or group containing one"),
        ));
    }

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

/// Returns `true` when `root_id` or any of its descendants in `items` carries a nominal `STRONG` `TYPEDEF`.
///
/// # Arguments
///
/// * `root_id` - Candidate root [`DataItemId`].
/// * `items` - Solved [`HirDataItem`] table.
#[must_use]
fn subtree_contains_strong_typedef(root_id: DataItemId, items: &[HirDataItem]) -> bool {
    let mut stack = vec![root_id];
    while let Some(cid) = stack.pop() {
        for it in items.iter().skip(cid.as_u32() as usize).take(1) {
            if it.strong_typedef.is_some() {
                return true;
            }
            stack.extend_from_slice(&it.children);
        }
    }
    false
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
        .get(&coblang_diag::FeatureRuleKey::FreeRedefinesPosition)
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
/// * `entry_kind` - Whether this entry is a group or elementary item.
/// * `parent_frame` - Enclosing group frame.
/// * `ctx` - Layout context.
fn validate_occurs_rules(
    entry: &DataEntry,
    lvl: u8,
    entry_kind: EntryKind,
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
        && parent_frame.is_some_and(|f| matches!(f.odo_nesting, OdoNesting::UnderOdo))
        && (ctx.dialect.complex_odo == OdoComplexity::SimpleIsoOnly
            || (ctx.dialect.base_dialect == Dialect::Gnu
                && ctx.dialect.odo_slide != coblang_diag::OdoSlidePolicy::SlideVariablyLocated
                && matches!(entry_kind, EntryKind::Elementary)))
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
            .get(&coblang_diag::FeatureRuleKey::TopLevelOccursClause)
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
            if occ.meta.dynamic_spec.is_some() {
                if ctx.section == HirStorageSection::Linkage {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0007InvalidLayout,
                        Some(occ.span),
                        String::from("`OCCURS DYNAMIC` item is not permitted in `LINKAGE SECTION`"),
                    ));
                }
            } else {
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
/// * `role` - Start (`RENAMES`) vs end (`THRU`) endpoint role.
/// * `span` - `RENAMES` clause span.
/// * `items` - Solved items slice.
/// * `ctx` - Layout context.
fn resolve_renames_endpoint(
    path: &[SymbolId],
    anchor: Option<DataItemId>,
    role: RenamesEndpointRole,
    span: SourceSpan,
    items: &[HirDataItem],
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<(DataItemId, HirDataItem)> {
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
            return items
                .get(single.as_u32() as usize)
                .map(|it| (*single, it.clone()));
        }
    }
    match ctx
        .symtab
        .resolve_symbol(ctx.scope, base, quals, span, ctx.interner, ctx.sink)
    {
        Some(ResolvedSymbol::DataItem(id)) => {
            items.get(id.as_u32() as usize).map(|it| (id, it.clone()))
        }
        Some(ResolvedSymbol::Condition88(_)) => {
            let msg = match role {
                RenamesEndpointRole::ThruEnd => {
                    "`RENAMES THRU` may not reference a level `88` condition-name"
                }
                RenamesEndpointRole::FromStart => {
                    "`RENAMES` may not reference a level `88` condition-name"
                }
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
    let Some((from_id, from_item)) = resolve_renames_endpoint(
        &ren.from,
        renames_anchor,
        RenamesEndpointRole::FromStart,
        ren.span,
        &out.items,
        ctx,
    ) else {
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
        strong_typedef: None,
        initial_value: None,
        span: entry.span,
    });
    if entry.flags.residency == ResidencyKind::ConstantSection
        || eff_parent.is_some_and(|pid| out.constant_section_items.contains(&pid))
        || out.constant_section_items.contains(&from_id)
    {
        out.constant_section_items.insert(item_id);
    }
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
    if level == LevelNumber::Condition88 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("`RENAMES` may not reference a level `88` condition-name"),
        ));
        return;
    }
    if !matches!(
        level,
        LevelNumber::Hierarchy(1) | LevelNumber::Independent77 | LevelNumber::Renames66
    ) {
        return;
    }
    let default_disp = match ctx.dialect.base_dialect {
        Dialect::Cobol60
        | Dialect::Cobol61
        | Dialect::Cobol61Extended
        | Dialect::Cobol65
        | Dialect::Cobol68
        | Dialect::Cobol74
        | Dialect::Cobol85
        | Dialect::Cobol2002
        | Dialect::Cobol2014
        | Dialect::Cobol2023 => coblang_diag::FeatureDisposition::Unconformable,
        Dialect::Gnu
        | Dialect::Default
        | Dialect::MicroFocus
        | Dialect::Ibm
        | Dialect::Bs2000
        | Dialect::Acu
        | Dialect::XOpen => coblang_diag::FeatureDisposition::Ok,
    };
    let disp = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::RenamesUncommonLevels)
        .copied()
        .unwrap_or(default_disp);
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
    while let Some(p) = items.get(cur.as_u32() as usize).and_then(|it| it.parent) {
        cur = p;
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
    while let Some(pid) = cur {
        if pid == ancestor {
            return true;
        }
        cur = items.get(pid.as_u32() as usize).and_then(|it| it.parent);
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
        let has_odo = pending_occurs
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
    let Some((thru_id, thru_item)) = resolve_renames_endpoint(
        thru_path,
        Some(from_anchor),
        RenamesEndpointRole::ThruEnd,
        ren.span,
        items,
        ctx,
    ) else {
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

/// Validates `ANY LENGTH` (and `ANY NUMERIC`) elementary `PICTURE` category and unit-length constraints (`syn_misc/0111`).
///
/// # Arguments
///
/// * `entry` - AST data entry carrying a non-fixed `length_mode`.
/// * `ty` - Solved [`HirType`].
/// * `item_name` - Optional item [`SymbolId`].
/// * `ctx` - Layout context.
fn validate_any_length_picture(
    entry: &DataEntry,
    ty: &HirType,
    item_name: Option<SymbolId>,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if entry.flags.length_mode != coblang_syntax::ast::LengthVariability::AnyLength {
        return;
    }
    let lbl = item_name
        .and_then(|s| ctx.interner.resolve_original(s).ok())
        .unwrap_or("FILLER")
        .to_owned();
    match ty {
        HirType::Alphanumeric { byte_len: 1, .. }
        | HirType::Utf8 { byte_len: 1 }
        | HirType::Utf8Chars { max_chars: 1, .. }
        | HirType::National { char_len: 1, .. }
        | HirType::Bit { bit_len: 1 } => {}
        HirType::Alphanumeric { .. }
        | HirType::Utf8 { .. }
        | HirType::Utf8Chars { .. }
        | HirType::National { .. }
        | HirType::Bit { .. } => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(entry.span),
                format!("'{lbl}' ANY LENGTH has invalid definition"),
            ));
        }
        _ => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0006InvalidPicture,
                Some(entry.span),
                format!("'{lbl}' ANY LENGTH must be PIC X, PIC U, PIC N or PIC 1"),
            ));
        }
    }
}

/// Validates an `ANY NUMERIC` elementary item (`PIC 9` of length 1, `syn_misc/0111`).
///
/// # Arguments
///
/// * `span` - Entry source span.
/// * `ty` - Solved [`HirType`].
/// * `item_name` - Optional item [`SymbolId`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_any_numeric_picture(
    span: SourceSpan,
    ty: &HirType,
    item_name: Option<SymbolId>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let is_ok = matches!(
        ty,
        HirType::ZonedDecimal {
            digits,
            scale,
            ..
        } if digits.get() == 1 && scale.get() == 0
    );
    if !is_ok {
        let lbl = item_name
            .and_then(|s| interner.resolve_original(s).ok())
            .unwrap_or("FILLER");
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0006InvalidPicture,
            Some(span),
            format!("'{lbl}' ANY NUMERIC must be PIC 9"),
        ));
    }
}

/// Returns `true` if `section` permits `78 VALUE NEXT` or `78 VALUE START OF` (`FILE`, `LINKAGE`, or `EXTERNAL`).
///
/// # Arguments
///
/// * `section` - Resolved [`HirStorageSection`] of the target item.
const fn is_valid_next_or_start_section(section: HirStorageSection) -> bool {
    matches!(
        section,
        HirStorageSection::FileSection(_)
            | HirStorageSection::Linkage
            | HirStorageSection::ExternalWorkingStorage { .. }
    )
}

/// Returns `true` if `child_id` is strictly nested inside `ancestor_id` in `items`.
///
/// # Arguments
///
/// * `child_id` - Candidate descendant [`DataItemId`].
/// * `ancestor_id` - Candidate ancestor [`DataItemId`].
/// * `items` - Partial or complete [`HirDataItem`] table.
fn is_layout_descendant(
    child_id: DataItemId,
    ancestor_id: DataItemId,
    items: &[HirDataItem],
) -> bool {
    let mut cur_opt = items
        .get(child_id.as_u32() as usize)
        .and_then(|it| it.parent);
    while let Some(cur) = cur_opt {
        if cur == ancestor_id {
            return true;
        }
        cur_opt = items.get(cur.as_u32() as usize).and_then(|it| it.parent);
    }
    false
}

/// Computes `(static_byte_len, is_variable_len)` for `target_id` even if `target_id` is still open on `stack`.
///
/// # Arguments
///
/// * `target_id` - Target [`DataItemId`].
/// * `stack` - Currently open [`AncestorFrame`] stack.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ptr_width` - Active target [`coblang_common::PointerByteWidth`].
fn inspect_const_length_target(
    target_id: DataItemId,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ptr_width: coblang_common::PointerByteWidth,
) -> (u32, bool) {
    let has_pending_odo = out.pending_occurs.iter().any(|(oid, _, occ)| {
        occ.depending_on.is_some()
            && (*oid == target_id || is_layout_descendant(*oid, target_id, &out.items))
    });
    let closed_var = out.dynamic_length_items.contains(&target_id)
        || out
            .items
            .get(target_id.as_u32() as usize)
            .is_some_and(|it| {
                matches!(
                    it.ty,
                    HirType::Group {
                        odo_presence: DynamicOdoPresence::HasDynamicOdo,
                        ..
                    }
                )
            });
    let is_var = has_pending_odo || closed_var;
    let byte_len = stack
        .iter()
        .position(|f| f.item_id == target_id)
        .map_or_else(
            || {
                out.items
                    .get(target_id.as_u32() as usize)
                    .map_or(1, |it| it.ty.static_byte_size_for_target(ptr_width).max(1))
            },
            |base_idx| {
                let open_slice = stack.get(base_idx..).unwrap_or(&[]);
                let mut end_off = open_slice.last().map_or(0, |f| f.cursor_offset);
                for frame in open_slice.iter().rev() {
                    let occ_cnt = out
                        .pending_occurs
                        .iter()
                        .find(|(oid, _, _)| *oid == frame.item_id)
                        .map_or(1, |(_, _, occ)| match occ.max {
                            OccursUpperBound::Bounded(m) => m.max(1),
                            OccursUpperBound::Unbounded => 1,
                        });
                    let elem_sz = end_off
                        .max(frame.cursor_offset)
                        .saturating_sub(frame.start_offset);
                    end_off = frame
                        .start_offset
                        .saturating_add(elem_sz.saturating_mul(occ_cnt));
                }
                let base_start = open_slice.first().map_or(0, |f| f.start_offset);
                end_off.saturating_sub(base_start).max(1)
            },
        );
    (byte_len, is_var)
}

/// Converts an unsigned integer byte offset into an unsigned [`HirConstValue::Decimal`].
///
/// # Arguments
///
/// * `val` - Unsigned byte offset.
/// * `interner` - Symbol interner.
fn u32_to_hir_decimal(val: u32, interner: &mut SymbolInterner) -> Option<HirConstValue> {
    let sym = interner.intern(&val.to_string()).ok()?;
    Some(HirConstValue::Decimal {
        text: sym,
        scale: ScaleFactor::ZERO,
        sign: HirDecimalSign::UnsignedOrEmbedded,
    })
}

/// Evaluates `78 <name> VALUE NEXT` (`syn_misc/0101`, `run_misc/0178`).
///
/// # Arguments
///
/// * `const_orig` - Original-case constant name.
/// * `span` - Entry span.
/// * `last_data_item` - Immediately preceding concrete data item in the active section, if any.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn eval_const_next_offset(
    const_orig: &str,
    span: SourceSpan,
    last_data_item: Option<DataItemId>,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<u32> {
    let Some(prev_id) = last_data_item else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("VALUE of '{const_orig}': NEXT target is invalid"),
        ));
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("no previous data-item found"),
        ));
        return None;
    };
    out.items.get(prev_id.as_u32() as usize).and_then(|prev| {
        if !is_valid_next_or_start_section(prev.section) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("VALUE of '{const_orig}': NEXT target is invalid"),
            ));
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from(
                    "target must be in FILE SECTION or LINKAGE SECTION or have the EXTERNAL clause",
                ),
            ));
            return None;
        }
        Some(
            prev.byte_offset.as_u32().saturating_add(
                prev.ty
                    .static_byte_size_for_target(ctx.dialect.pointer_width),
            ),
        )
    })
}

/// Evaluates `78 <name> VALUE START OF <target>` (`syn_misc/0101`, `run_misc/0178`).
///
/// # Arguments
///
/// * `const_orig` - Original-case constant name.
/// * `target_sym` - Target field [`SymbolId`].
/// * `span` - Entry span.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn eval_const_start_of(
    const_orig: &str,
    target_sym: SymbolId,
    span: SourceSpan,
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<u32> {
    let target_orig = ctx
        .interner
        .resolve_original(target_sym)
        .unwrap_or("target")
        .to_owned();
    let Some(ResolvedSymbol::DataItem(tid)) =
        ctx.symtab
            .resolve_symbol(ctx.scope, target_sym, &[], span, ctx.interner, ctx.sink)
    else {
        return None;
    };
    out.items.get(tid.as_u32() as usize).and_then(|item| {
        if !is_valid_next_or_start_section(item.section) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("VALUE of '{const_orig}': START OF target '{target_orig}' is invalid"),
            ));
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                String::from(
                    "target must be in FILE SECTION or LINKAGE SECTION or have the EXTERNAL clause",
                ),
            ));
            return None;
        }
        Some(item.byte_offset.as_u32())
    })
}

/// Evaluates `LENGTH OF <target>` inside a `78` or `01 CONSTANT` expression (`syn_misc/0123`, `run_misc/0178`).
///
/// # Arguments
///
/// * `const_orig` - Original-case constant name.
/// * `target_sym` - Target data item [`SymbolId`].
/// * `span` - Entry span.
/// * `stack` - Currently open [`AncestorFrame`] stack.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn eval_const_length_of(
    const_orig: &str,
    target_sym: SymbolId,
    span: SourceSpan,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<i128> {
    let target_orig = ctx
        .interner
        .resolve_original(target_sym)
        .unwrap_or("target")
        .to_owned();
    let disallow_len = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::LengthInDataDivision)
        .map_or(
            ctx.dialect.base_dialect == Dialect::Ibm
                && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict,
            |d| {
                matches!(
                    d,
                    coblang_diag::FeatureDisposition::Error
                        | coblang_diag::FeatureDisposition::Unconformable
                )
            },
        );
    if disallow_len {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("LENGTH OF '{target_orig}' not allowed outside of Procedure Division"),
        ));
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("constant item '{const_orig}' requires a VALUE clause"),
        ));
        return None;
    }
    if let Ok(target_canon) = ctx.interner.resolve_canonical(target_sym) {
        let builtin_len = match target_canon {
            "POINTER" | "PROGRAM-POINTER" | "FUNCTION-POINTER" => {
                Some(i128::from(ctx.dialect.pointer_width.as_u8()))
            }
            "BINARY-DOUBLE" | "FLOAT-LONG" => Some(8_i128),
            "SIGNED-LONG" | "UNSIGNED-LONG" | "BINARY-C-LONG" => {
                Some(i128::from(ctx.dialect.data_model.c_long_byte_width()))
            }
            "BINARY-LONG" | "SIGNED-INT" | "UNSIGNED-INT" | "FLOAT-SHORT" => Some(4_i128),
            "BINARY-SHORT" | "SIGNED-SHORT" | "UNSIGNED-SHORT" => Some(2_i128),
            "BINARY-CHAR" => Some(1_i128),
            _ => None,
        };
        if let Some(bl) = builtin_len {
            return Some(bl);
        }
    }
    let Some(ResolvedSymbol::DataItem(tid)) =
        ctx.symtab
            .resolve_symbol(ctx.scope, target_sym, &[], span, ctx.interner, ctx.sink)
    else {
        return None;
    };
    let (byte_len, is_var) =
        inspect_const_length_target(tid, stack, out, ctx.dialect.pointer_width);
    if is_var {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("variable length item not allowed here"),
        ));
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("constant item '{const_orig}' requires a VALUE clause"),
        ));
        return None;
    }
    Some(i128::from(byte_len))
}

/// Token inside a `78 VALUE` or `01 CONSTANT` compile-time expression (`run_misc/0178`, `0179`).
#[derive(Clone, Debug)]
enum ConstExprTok {
    /// Truncated signed integer operand.
    Int(i128),
    /// Byte-string operand for `&` concatenation.
    Bytes(Vec<u8>),
    /// Binary `+`.
    Add,
    /// Binary `-`.
    Sub,
    /// Binary `*`.
    Mul,
    /// Binary `/`.
    Div,
    /// String concatenation `&`.
    Concat,
    /// Left parenthesis `(`.
    LParen,
    /// Right parenthesis `)`.
    RParen,
}

/// Parses a numeric literal text (integer or decimal) into a truncated `i128` value.
///
/// # Arguments
///
/// * `txt` - Literal source text (e.g. `"12.35"`, `"-4"`, `"+12"`).
fn parse_truncated_i128(txt: &str) -> Option<i128> {
    let trimmed = txt.trim();
    let int_part = trimmed.split(['.', ',']).next().unwrap_or(trimmed);
    if int_part.is_empty() || int_part == "+" || int_part == "-" {
        return Some(0);
    }
    int_part.parse::<i128>().ok()
}

/// Evaluates a tokenized constant expression using either left-to-right (`78`) or standard (`01 CONSTANT`) precedence.
///
/// # Arguments
///
/// * `tokens` - Token slice.
/// * `pos` - Current cursor index into `tokens`.
/// * `left_to_right` - `true` for `78 VALUE` left-to-right precedence, `false` for `01 CONSTANT` normal precedence.
fn eval_const_int_expr(
    tokens: &[ConstExprTok],
    pos: &mut usize,
    left_to_right: bool,
) -> Option<i128> {
    if left_to_right {
        let mut acc = eval_const_int_primary(tokens, pos, left_to_right)?;
        while let Some(op) = tokens.get(*pos) {
            match op {
                ConstExprTok::Add => {
                    *pos += 1;
                    acc = acc.saturating_add(eval_const_int_primary(tokens, pos, left_to_right)?);
                }
                ConstExprTok::Sub => {
                    *pos += 1;
                    acc = acc.saturating_sub(eval_const_int_primary(tokens, pos, left_to_right)?);
                }
                ConstExprTok::Mul => {
                    *pos += 1;
                    acc = acc.saturating_mul(eval_const_int_primary(tokens, pos, left_to_right)?);
                }
                ConstExprTok::Div => {
                    *pos += 1;
                    let rhs = eval_const_int_primary(tokens, pos, left_to_right)?;
                    acc = acc.checked_div(rhs).unwrap_or(0);
                }
                _ => break,
            }
        }
        Some(acc)
    } else {
        let mut acc = eval_const_int_term(tokens, pos)?;
        while let Some(op) = tokens.get(*pos) {
            match op {
                ConstExprTok::Add => {
                    *pos += 1;
                    acc = acc.saturating_add(eval_const_int_term(tokens, pos)?);
                }
                ConstExprTok::Sub => {
                    *pos += 1;
                    acc = acc.saturating_sub(eval_const_int_term(tokens, pos)?);
                }
                _ => break,
            }
        }
        Some(acc)
    }
}

/// Evaluates `*` and `/` terms under standard `01 CONSTANT` operator precedence.
///
/// # Arguments
///
/// * `tokens` - Token slice.
/// * `pos` - Current cursor index into `tokens`.
fn eval_const_int_term(tokens: &[ConstExprTok], pos: &mut usize) -> Option<i128> {
    let mut acc = eval_const_int_primary(tokens, pos, false)?;
    while let Some(op) = tokens.get(*pos) {
        match op {
            ConstExprTok::Mul => {
                *pos += 1;
                acc = acc.saturating_mul(eval_const_int_primary(tokens, pos, false)?);
            }
            ConstExprTok::Div => {
                *pos += 1;
                let rhs = eval_const_int_primary(tokens, pos, false)?;
                acc = acc.checked_div(rhs).unwrap_or(0);
            }
            _ => break,
        }
    }
    Some(acc)
}

/// Evaluates a primary integer constant atom, unary sign, or parenthesized subexpression.
///
/// # Arguments
///
/// * `tokens` - Token slice.
/// * `pos` - Current cursor index into `tokens`.
/// * `left_to_right` - Active precedence mode for parenthesized subexpressions.
fn eval_const_int_primary(
    tokens: &[ConstExprTok],
    pos: &mut usize,
    left_to_right: bool,
) -> Option<i128> {
    match tokens.get(*pos)? {
        ConstExprTok::Int(v) => {
            *pos += 1;
            Some(*v)
        }
        ConstExprTok::Add => {
            *pos += 1;
            eval_const_int_primary(tokens, pos, left_to_right)
        }
        ConstExprTok::Sub => {
            *pos += 1;
            eval_const_int_primary(tokens, pos, left_to_right).map(i128::saturating_neg)
        }
        ConstExprTok::LParen => {
            *pos += 1;
            let inner = eval_const_int_expr(tokens, pos, left_to_right)?;
            if matches!(tokens.get(*pos), Some(ConstExprTok::RParen)) {
                *pos += 1;
            }
            Some(inner)
        }
        _ => None,
    }
}

/// Evaluates a multi-atom `ValueClause` expression for `78 VALUE` or `01 CONSTANT` (`syn_misc/0101, 0123`, `run_misc/0178, 0179`).
///
/// # Arguments
///
/// * `entry` - Constant [`DataEntry`].
/// * `vc` - Parsed [`ValueClause`].
/// * `const_orig` - Original-case constant name.
/// * `last_data_item` - Preceding data item in the active section.
/// * `stack` - Currently open [`AncestorFrame`] stack.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn eval_constant_value_clause(
    entry: &DataEntry,
    vc: &ValueClause,
    const_orig: &str,
    last_data_item: Option<DataItemId>,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<HirConstValue> {
    if let [single] = vc.values.as_slice() {
        if let ValueAtom::Identifier(sym) = single.low {
            let canon = ctx.interner.resolve_canonical(sym).unwrap_or("");
            if canon == "NEXT" {
                let off = eval_const_next_offset(const_orig, entry.span, last_data_item, out, ctx)?;
                return u32_to_hir_decimal(off, ctx.interner);
            }
        }
        return crate::m17_charset::atom_to_hir_const_m17(
            &single.low,
            ctx.scope,
            ctx.symtab,
            ctx.dialect,
        );
    }
    if let [first, second] = vc.values.as_slice()
        && let (ValueAtom::Identifier(kw), ValueAtom::Identifier(target_sym)) =
            (&first.low, &second.low)
    {
        let kw_canon = ctx.interner.resolve_canonical(*kw).unwrap_or("");
        if kw_canon == "START" {
            let off = eval_const_start_of(const_orig, *target_sym, entry.span, out, ctx)?;
            return u32_to_hir_decimal(off, ctx.interner);
        }
        if kw_canon == "FROM" {
            return crate::m17_charset::atom_to_hir_const_m17(
                &second.low,
                ctx.scope,
                ctx.symtab,
                ctx.dialect,
            );
        }
    }

    let toks =
        tokenize_constant_value_clause(entry, vc, const_orig, last_data_item, stack, out, ctx)?;

    if toks
        .iter()
        .any(|t| matches!(t, ConstExprTok::Concat | ConstExprTok::Bytes(_)))
    {
        let mut buf = Vec::new();
        for tok in &toks {
            match tok {
                ConstExprTok::Bytes(b) => buf.extend_from_slice(b),
                ConstExprTok::Concat | ConstExprTok::Sub => {}
                _ => return None,
            }
        }
        return Some(HirConstValue::Bytes(buf));
    }

    let mut pos = 0_usize;
    let is_78 = entry.level == LevelNumber::Constant78;
    let val = eval_const_int_expr(&toks, &mut pos, is_78)?;
    let is_acu_length_78 = ctx.dialect.base_dialect == Dialect::Acu
        && val >= 0
        && vc.values.first().is_some_and(|v| {
            matches!(
                v.low,
                ValueAtom::Identifier(s) if ctx.interner.resolve_canonical(s).ok() == Some("LENGTH")
            )
        });
    let abs_str = if is_acu_length_78 {
        format!("{:010}", val.unsigned_abs())
    } else {
        val.unsigned_abs().to_string()
    };
    let text = ctx.interner.intern(&abs_str).ok()?;
    let sign = if val < 0 {
        HirDecimalSign::Negative
    } else {
        HirDecimalSign::UnsignedOrEmbedded
    };
    Some(HirConstValue::Decimal {
        text,
        scale: ScaleFactor::ZERO,
        sign,
    })
}

/// Maps an arithmetic, concatenation, or parenthesis token string to [`ConstExprTok`].
///
/// # Arguments
///
/// * `canon` - Canonicalized uppercase token text.
fn operator_const_expr_tok(canon: &str) -> Option<ConstExprTok> {
    match canon {
        "+" => Some(ConstExprTok::Add),
        "-" => Some(ConstExprTok::Sub),
        "*" => Some(ConstExprTok::Mul),
        "/" => Some(ConstExprTok::Div),
        "&" => Some(ConstExprTok::Concat),
        "(" => Some(ConstExprTok::LParen),
        ")" => Some(ConstExprTok::RParen),
        _ => None,
    }
}

/// Tokenizes a multi-atom constant [`ValueClause`] into [`ConstExprTok`] items.
///
/// # Arguments
///
/// * `entry` - Constant [`DataEntry`].
/// * `vc` - Parsed [`ValueClause`].
/// * `const_orig` - Original-case constant name.
/// * `last_data_item` - Preceding data item in the active section.
/// * `stack` - Currently open [`AncestorFrame`] stack.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn tokenize_constant_value_clause(
    entry: &DataEntry,
    vc: &ValueClause,
    const_orig: &str,
    last_data_item: Option<DataItemId>,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<Vec<ConstExprTok>> {
    let mut toks = Vec::with_capacity(vc.values.len());
    let mut idx = 0_usize;
    while let Some(vr) = vc.values.get(idx) {
        match &vr.low {
            ValueAtom::Integer(sym) | ValueAtom::Float(sym) => {
                let txt = ctx.interner.resolve_original(*sym).unwrap_or("0");
                toks.push(ConstExprTok::Int(parse_truncated_i128(txt)?));
            }
            ValueAtom::Decimal {
                digits,
                scale,
                sign,
            } => {
                let txt = ctx.interner.resolve_original(*digits).unwrap_or("0");
                let sc = usize::try_from(scale.get().max(0)).unwrap_or(0);
                let int_txt = if sc >= txt.len() {
                    "0"
                } else {
                    txt.get(..txt.len() - sc).unwrap_or("0")
                };
                let mag = parse_truncated_i128(int_txt)?;
                let signed_v = if *sign == coblang_syntax::LiteralSign::Negative {
                    -mag
                } else {
                    mag
                };
                toks.push(ConstExprTok::Int(signed_v));
            }
            ValueAtom::String { bytes, .. } => {
                toks.push(ConstExprTok::Bytes(bytes.clone()));
            }
            ValueAtom::Identifier(sym) => {
                let canon = ctx
                    .interner
                    .resolve_canonical(*sym)
                    .unwrap_or("")
                    .to_owned();
                if let Some(op) = operator_const_expr_tok(&canon) {
                    toks.push(op);
                } else {
                    match canon.as_str() {
                        "NEXT" => {
                            let off = eval_const_next_offset(
                                const_orig,
                                entry.span,
                                last_data_item,
                                out,
                                ctx,
                            )?;
                            toks.push(ConstExprTok::Int(i128::from(off)));
                        }
                        "START" => {
                            let next_vr = vc.values.get(idx + 1)?;
                            let ValueAtom::Identifier(tsym) = next_vr.low else {
                                return None;
                            };
                            idx += 1;
                            let off = eval_const_start_of(const_orig, tsym, entry.span, out, ctx)?;
                            toks.push(ConstExprTok::Int(i128::from(off)));
                        }
                        "LENGTH" => {
                            let next_vr = vc.values.get(idx + 1)?;
                            let ValueAtom::Identifier(tsym) = next_vr.low else {
                                return None;
                            };
                            idx += 1;
                            let len_val = eval_const_length_of(
                                const_orig, tsym, entry.span, stack, out, ctx,
                            )?;
                            toks.push(ConstExprTok::Int(len_val));
                        }
                        _ => match ctx.symtab.resolve_symbol_silent(ctx.scope, *sym, &[]) {
                            Some(ResolvedSymbol::Constant(HirConstValue::Bytes(b))) => {
                                toks.push(ConstExprTok::Bytes(b));
                            }
                            Some(ResolvedSymbol::Constant(HirConstValue::Decimal {
                                text,
                                sign,
                                ..
                            })) => {
                                let txt = ctx.interner.resolve_original(text).unwrap_or("0");
                                let mag = parse_truncated_i128(txt)?;
                                let signed = if sign == HirDecimalSign::Negative {
                                    -mag
                                } else {
                                    mag
                                };
                                toks.push(ConstExprTok::Int(signed));
                            }
                            _ => return None,
                        },
                    }
                }
            }
            ValueAtom::Figurative(_) => return None,
        }
        idx += 1;
    }
    Some(toks)
}

/// Validates and registers a level-`78` or `01 CONSTANT` compile-time constant entry.
///
/// # Arguments
///
/// * `entry` - Constant [`DataEntry`].
/// * `last_data_item` - Preceding data item in the active section (`NEXT` target).
/// * `stack` - Currently open [`AncestorFrame`] stack.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
fn handle_constant_78(
    entry: &DataEntry,
    last_data_item: Option<DataItemId>,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if entry.level == LevelNumber::Constant78 {
        let default_disp = if ctx.dialect.is_strict_standard_cobol() {
            coblang_diag::FeatureDisposition::Unconformable
        } else {
            coblang_diag::FeatureDisposition::Ok
        };
        let disp = ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::Constant78)
            .copied()
            .unwrap_or(default_disp);
        if matches!(
            disp,
            coblang_diag::FeatureDisposition::Error
                | coblang_diag::FeatureDisposition::Unconformable
        ) {
            let code = if disp == coblang_diag::FeatureDisposition::Unconformable {
                DiagnosticCode::E0009DialectUnconformable
            } else {
                DiagnosticCode::E0007InvalidLayout
            };
            ctx.sink.emit(Diagnostic::error(
                code,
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
    let const_orig = ctx
        .interner
        .resolve_original(sym)
        .unwrap_or("constant")
        .to_owned();
    let Some(vc) = &entry.value else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            format!("constant item '{const_orig}' requires a VALUE clause"),
        ));
        return;
    };
    let cval = eval_constant_value_clause(entry, vc, &const_orig, last_data_item, stack, out, ctx)
        .unwrap_or_else(|| HirConstValue::Decimal {
            text: ctx.interner.intern("0").unwrap_or(SymbolId::new(0)),
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        });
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
        check_cond88_atom_domain(&vr.low, &parent_ty, vr.span, ctx);
        if vr.high.is_none() {
            check_cond88_atom_constant_size(&vr.low, &parent_ty, &parent_lbl, entry.span, ctx);
        }
        if let Some(hi) = &vr.high {
            check_cond88_atom_domain(hi, &parent_ty, vr.span, ctx);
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
/// * `scope_flags` - Structural group/`REDEFINES`/`ODO` nesting flags.
/// * `ctx` - Layout context.
fn validate_value_clause(
    entry_and_vc: (&DataEntry, &ValueClause),
    ty_and_dims: (&HirType, &[HirOccursDim]),
    scope_flags: ValueClauseScope,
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
    if matches!(scope_flags.redefines, RedefinesNesting::UnderRedefines)
        && !(matches!(entry.name, DataEntryName::Filler)
            && ctx.dialect.base_dialect == Dialect::Cobol2023)
        && ctx.dialect.base_dialect != Dialect::MicroFocus
        && ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::RedefinesWithValue)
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
    if matches!(scope_flags.odo, OdoNesting::UnderOdo)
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

    validate_value_arity_against_dims(entry, vc, dims, scope_flags.kind, ctx);

    match scope_flags.kind {
        EntryKind::Group => {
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
        }
        EntryKind::Elementary => {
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
}

/// Validates `VALUE` / `VALUES ARE` element counts against `OCCURS` table dimensions.
///
/// # Arguments
///
/// * `entry` - Owning AST [`DataEntry`].
/// * `vc` - Parsed [`ValueClause`].
/// * `dims` - Effective [`HirOccursDim`] slice.
/// * `entry_kind` - Whether `entry` is a group or elementary item.
/// * `ctx` - Layout context.
fn validate_value_arity_against_dims(
    entry: &DataEntry,
    vc: &ValueClause,
    dims: &[HirOccursDim],
    entry_kind: EntryKind,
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
    } else if matches!(entry_kind, EntryKind::Elementary) {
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

/// Checks compatibility of a level-`88` condition-name `ValueAtom` with `ty` (allowing signed/out-of-range
/// numeric literals that are diagnosed via `-Wconstant-expression` rather than unsigned `VALUE` errors).
///
/// # Arguments
///
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Parent [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
fn check_cond88_atom_domain(
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if matches!(atom, ValueAtom::Integer(_) | ValueAtom::Decimal { .. })
        && matches!(
            ty.category(),
            DataCategory::Numeric | DataCategory::NumericEdited
        )
    {
        return;
    }
    check_atom_domain(atom, ty, span, ctx);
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
        ValueAtom::String { prefix, .. } => {
            if *prefix == coblang_syntax::StringPrefix::HpOctal {
                return;
            }
            if ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed
                && matches!(ctx.dialect.base_dialect, Dialect::Gnu | Dialect::Default)
            {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    Some(span),
                    String::from("numeric value is expected"),
                ));
            } else {
                emit_value_type_warning_or_error(
                    span,
                    String::from("non-numeric literal in `VALUE` clause of numeric data item"),
                    ctx,
                );
            }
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

/// Resolved `OCCURS DEPENDING ON` binding coordinates for [`validate_and_bind_odo_object`].
struct OdoObjectBinding {
    /// Owning `OCCURS` table item identifier.
    table_id: DataItemId,
    /// Dimension index inside `table_id`.
    dim_idx: usize,
    /// Resolved `DEPENDING ON` object item identifier.
    odo_id: DataItemId,
    /// Unqualified symbol of the `DEPENDING ON` object.
    base: SymbolId,
    /// Source span of the `DEPENDING ON` reference.
    dep_sp: SourceSpan,
}

/// Validates a resolved `OCCURS DEPENDING ON` object item and propagates it across `out.items`.
///
/// # Arguments
///
/// * `out` - Mutable [`SolvedDataLayout`].
/// * `binding` - Resolved `DEPENDING ON` coordinates.
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_and_bind_odo_object(
    out: &mut SolvedDataLayout,
    binding: &OdoObjectBinding,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let OdoObjectBinding {
        table_id,
        dim_idx,
        odo_id,
        base,
        dep_sp,
    } = *binding;
    let allow_float_odo = matches!(
        dialect.base_dialect,
        Dialect::Gnu | Dialect::Default | Dialect::Acu | Dialect::MicroFocus
    ) || dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed;
    let is_int = out
        .items
        .get(odo_id.as_u32() as usize)
        .is_some_and(|odo_item| match &odo_item.ty {
            HirType::ZonedDecimal { scale, .. }
            | HirType::PackedDecimal { scale, .. }
            | HirType::BinaryInt { scale, .. } => scale.get() == 0,
            HirType::FloatBinary { .. } | HirType::FloatDecimal { .. } => allow_float_odo,
            _ => false,
        });
    if !is_int {
        let lbl = interner.resolve_original(base).unwrap_or("ODO object");
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dep_sp),
            format!(
                "'{lbl}' is not numeric (`DEPENDING ON` object must be an elementary integer data item)"
            ),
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
        && let Some(odo_sp) = variably_located_item_span(odo_id, &out.items)
    {
        let lbl = interner.resolve_original(base).unwrap_or("ODO object");
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Others,
            Some(odo_sp),
            format!("`{lbl}` does not have a fixed location"),
        ));
    }
    propagate_depending_on(&mut out.items, table_id, dim_idx, odo_id);
}

/// Resolves deferred `OCCURS DEPENDING ON` objects, `VARYING` items, dynamic-length ancestors, and `KEY` lists.
///
/// # Arguments
///
/// * `_data` - Enclosing [`DataDivision`] AST node.
/// * `scope` - Active [`ScopeId`] for resolving `DEPENDING ON` and `VARYING` symbols.
/// * `out` - Mutable [`SolvedDataLayout`] receiving bound ODO/key/varying metadata.
/// * `dialect` - Active [`DialectConfig`].
/// * `symtab` - Mutable [`SymbolTable`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn resolve_odo_targets(
    _data: &DataDivision,
    scope: ScopeId,
    out: &mut SolvedDataLayout,
    dialect: &DialectConfig,
    symtab: &mut SymbolTable,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let pending = core::mem::take(&mut out.pending_occurs);
    for (table_id, dim_idx, occ) in pending {
        resolve_occurs_varying_specs(table_id, dim_idx, &occ, scope, out, symtab);
        if let Some(ref ds) = occ.meta.dynamic_spec {
            crate::cobol2014::bind_dynamic_capacity_table(
                (table_id, dim_idx),
                &occ,
                ds,
                scope,
                out,
                (symtab, interner),
                sink,
            );
        } else if occ.max == OccursUpperBound::Unbounded {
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
        {
            match symtab.resolve_symbol(scope, base, quals, dep_sp, interner, sink) {
                Some(ResolvedSymbol::DataItem(odo_id)) => {
                    validate_and_bind_odo_object(
                        out,
                        &OdoObjectBinding {
                            table_id,
                            dim_idx,
                            odo_id,
                            base,
                            dep_sp,
                        },
                        dialect,
                        interner,
                        sink,
                    );
                }
                Some(ResolvedSymbol::Condition88(_)) => {
                    let orig = interner.resolve_original(base).unwrap_or("item");
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(dep_sp),
                        format!("condition-name not allowed here: '{orig}'"),
                    ));
                }
                _ => {}
            }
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
            let _ignored = out
                .items
                .get_mut(table_id.as_u32() as usize)
                .and_then(|it| it.dimensions.get_mut(dim_idx))
                .map(|dim| dim.keys = resolved_keys);
        }
    }

    let pending_l = core::mem::take(&mut out.pending_pic_l);
    for (pic_id, path, dep_sp, ord) in pending_l {
        if let Some((&base, quals)) = path.split_first()
            && let Some(ResolvedSymbol::DataItem(odo_id)) =
                symtab.resolve_symbol(scope, base, quals, dep_sp, interner, sink)
        {
            let is_num = out
                .items
                .get(odo_id.as_u32() as usize)
                .is_some_and(|it| it.ty.category() == DataCategory::Numeric);
            if is_num {
                let _ignored = out.pic_l_depending.insert(pic_id, (odo_id, ord));
            } else {
                let orig = interner.resolve_original(base).unwrap_or("item");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(dep_sp),
                    format!("'{orig}' is not numeric"),
                ));
            }
        }
    }
}

/// Resolves `OCCURS ... VARYING` clauses on `(table_id, dim_idx)` into `out.occurs_varying`, synthesizing
/// implicit 64-bit integer index items when an index symbol was not explicitly declared in `DATA DIVISION`.
///
/// # Arguments
///
/// * `table_id` - Owning `OCCURS` table [`DataItemId`].
/// * `dim_idx` - Dimension index on `table_id`.
/// * `occ` - Parsed [`OccursClause`].
/// * `scope` - Active [`ScopeId`].
/// * `out` - Mutable [`SolvedDataLayout`].
/// * `symtab` - Mutable [`SymbolTable`].
fn resolve_occurs_varying_specs(
    table_id: DataItemId,
    dim_idx: usize,
    occ: &OccursClause,
    scope: ScopeId,
    out: &mut SolvedDataLayout,
    symtab: &mut SymbolTable,
) {
    if occ.meta.varying_specs.is_empty() {
        return;
    }
    let mut solved = Vec::with_capacity(occ.meta.varying_specs.len());
    for vspec in &occ.meta.varying_specs {
        let index_item = if let Some(ResolvedSymbol::DataItem(existing_id)) =
            symtab.resolve_symbol_silent(scope, vspec.index_sym, &[])
        {
            existing_id
        } else {
            let new_id = DataItemId::new(u32::try_from(out.items.len()).unwrap_or(0));
            out.items.push(HirDataItem {
                id: new_id,
                scope,
                name: Some(vspec.index_sym),
                level: LevelNumber::Independent77,
                parent: None,
                children: Vec::new(),
                section: HirStorageSection::WorkingStorage,
                ty: HirType::BinaryInt {
                    byte_width: 8,
                    digits: coblang_common::DigitCount::try_new(18)
                        .unwrap_or(coblang_common::DigitCount::ONE),
                    scale: ScaleFactor::ZERO,
                    sign: Signedness::Signed,
                    endian: BinaryEndianness::Native,
                    trunc: TruncationPolicy::FullBinaryRange,
                },
                byte_offset: ByteOffset::ZERO,
                total_byte_size: 8,
                dimensions: Vec::new(),
                redefines: None,
                strong_typedef: None,
                initial_value: None,
                span: occ.span,
            });
            symtab.insert_symbol(
                scope,
                vspec.index_sym,
                SymbolCandidate {
                    target: ResolvedSymbol::DataItem(new_id),
                    qualifiers: Vec::new(),
                    visibility: GlobalVisibility::Local,
                },
            );
            new_id
        };
        solved.push(SolvedVaryingSpec {
            index_item,
            from: vspec.from.clone(),
            by: vspec.by.clone(),
        });
    }
    let _ignored = out.occurs_varying.insert((table_id, dim_idx), solved);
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
                let _ignored = item
                    .dimensions
                    .get_mut(dim_idx)
                    .map(|d| d.depending_on = Some(odo_id));
                item.children.clone()
            });
        work.extend_from_slice(&children);
    }
}

/// Returns `Some(span)` when `item_id` follows an earlier `OCCURS DEPENDING ON` sibling inside the same `01` record.
///
/// # Arguments
///
/// * `item_id` - Candidate [`DataItemId`].
/// * `items` - Solved [`HirDataItem`] arena.
#[must_use]
fn variably_located_item_span(item_id: DataItemId, items: &[HirDataItem]) -> Option<SourceSpan> {
    items.get(item_id.as_u32() as usize).and_then(|item| {
        let mut root_id = item_id;
        let mut ancestors = BTreeSet::new();
        let mut cur = item.parent;
        while let Some(pid) = cur {
            let _ignored = ancestors.insert(pid);
            root_id = pid;
            cur = items.get(pid.as_u32() as usize).and_then(|it| it.parent);
        }
        if root_id == item_id {
            return None;
        }
        let start = (root_id.as_u32() as usize).saturating_add(1);
        let end = item_id.as_u32() as usize;
        for cand in items.get(start..end).unwrap_or(&[]) {
            if !ancestors.contains(&cand.id)
                && cand.redefines.is_none()
                && is_strict_descendant_of(cand.id, root_id, items)
                && cand.dimensions.iter().any(|d| d.depending_on.is_some())
            {
                return Some(item.span);
            }
        }
        None
    })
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
        let idx_default_num = ctx
            .dialect
            .default_byte
            .map_or(1_i64, |fb| i64::from(i32::from_ne_bytes([fb; 4])));
        let idx_sign = if idx_default_num < 0 {
            HirDecimalSign::Negative
        } else {
            HirDecimalSign::UnsignedOrEmbedded
        };
        let init_val = ctx
            .interner
            .intern(&idx_default_num.unsigned_abs().to_string())
            .ok()
            .map(|text| HirConstValue::Decimal {
                text,
                scale: ScaleFactor::ZERO,
                sign: idx_sign,
            });
        let idx_sec = if ctx.section == HirStorageSection::LocalStorage {
            HirStorageSection::LocalStorage
        } else {
            HirStorageSection::WorkingStorage
        };
        out.items.push(HirDataItem {
            id,
            scope: ctx.scope,
            name: Some(idx_sym),
            level: LevelNumber::Independent77,
            parent: None,
            children: Vec::new(),
            section: idx_sec,
            ty: HirType::Index,
            byte_offset: ByteOffset::ZERO,
            total_byte_size: ctx.dialect.pointer_width.as_u32(),
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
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
    let parent_from_typedef = entries.get(idx).is_some_and(|e| {
        e.clause_counts.typedef_origin
            != coblang_syntax::ast::data_div::TypedefExpansionOrigin::SourceEntry
    });
    let mut scan = idx + 1;
    while let Some(next) = entries.get(scan) {
        if parent_from_typedef
            && next.clause_counts.typedef_origin
                != coblang_syntax::ast::data_div::TypedefExpansionOrigin::ExpandedChild
        {
            return false;
        }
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
    let align = rule.alignment_for_item_with_ptr_width(sync, usage, ty, dialect.pointer_width);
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
        if !inner.is_empty() && !inner.bytes().all(|b| b.is_ascii_digit()) {
            if let Some(val) = eval_pic_const_expr(inner, ctx) {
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
            } else if ctx
                .interner
                .lookup(inner)
                .and_then(|sym| ctx.symtab.resolve_symbol_silent(ctx.scope, sym, &[]))
                .is_some_and(|r| matches!(r, ResolvedSymbol::Constant(_)))
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0006InvalidPicture,
                    Some(span),
                    format!("'{inner}' is not an unsigned positive integer"),
                ));
                out.push('1');
            } else {
                out.push_str(after_open.get(..close).unwrap_or(""));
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
    let ResolvedSymbol::Constant(cval) = ctx.symtab.resolve_symbol_silent(ctx.scope, sym, &[])?
    else {
        return None;
    };
    let HirConstValue::Decimal { text, scale, sign } = cval else {
        return Some(0);
    };
    if scale.get() != 0 {
        return Some(0);
    }
    let orig = ctx.interner.resolve_original(text).unwrap_or("").trim();
    let is_neg = sign == HirDecimalSign::Negative || orig.starts_with('-');
    let mag = orig.trim_start_matches(['+', '-']).parse::<i128>().ok()?;
    Some(if is_neg { -mag } else { mag })
}

/// Unit tests for `SyncDialectRule`, `OCCURS`/`ODO`/`ODOSLIDE`, `REDEFINES`/`66 RENAMES`, and `VALUE` layout validation.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use coblang_common::{DigitCount, SourceFormat};
    use coblang_diag::{BinarySizePolicy, FeatureDisposition, SourceMap, WarningPolicy};
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_syntax::ast::CompilationUnit;
    use coblang_syntax::parse_preprocessed_unit;

    /// Extracts the [`DataDivision`] of the first program unit in `grp`, or [`DataDivision::default`].
    ///
    /// # Arguments
    ///
    /// * `grp` - Parsed compilation group.
    fn first_program_data(grp: coblang_syntax::ast::CompilationGroup) -> DataDivision {
        match grp.units.into_iter().next() {
            Some(CompilationUnit::Program(p)) => p.data,
            _ => DataDivision::default(),
        }
    }

    /// Parses `src` under `dcfg` and returns the first program's [`DataDivision`].
    ///
    /// # Arguments
    ///
    /// * `src` - Free-format COBOL source text.
    /// * `dcfg` - Active [`DialectConfig`].
    /// * `interner` - Shared [`SymbolInterner`].
    /// * `sink` - [`DiagnosticSink`] collecting parse diagnostics.
    fn parse_data_for_test(
        src: &str,
        dcfg: &DialectConfig,
        interner: &mut SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> DataDivision {
        let mut sm = SourceMap::new();
        let resolver = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        preprocess_source_file("lay.cob", Path::new("."), src, &pp_cfg, &mut sm, sink)
            .ok()
            .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, interner, sink).ok())
            .map_or_default(first_program_data)
    }

    /// Solves free-form COBOL `src` under `dcfg` and returns `(SolvedDataLayout, Vec<String>)`.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-form COBOL source text.
    /// * `dcfg` - Active [`DialectConfig`].
    fn solve_src(src: &str, dcfg: &DialectConfig) -> (SolvedDataLayout, Vec<String>) {
        let mut interner = SymbolInterner::new();
        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        let _ignored = pol.apply_cli_flag("-Wredefinition");
        let mut sink = DiagnosticSink::new(pol, 250);
        let data = parse_data_for_test(src, dcfg, &mut interner, &mut sink);
        let mut symtab = SymbolTable::default();
        let scope = symtab.create_scope(None);
        let out = solve_data_division(
            &data,
            scope,
            PictureContext::default(),
            dcfg,
            &mut symtab,
            &mut interner,
            &mut sink,
        )
        .unwrap_or_default();
        let msgs = sink
            .diagnostics()
            .iter()
            .map(|d| d.message.clone())
            .collect();
        (out, msgs)
    }

    /// Exercises `SyncDialectRule` alignment tables and custom/disabled special registers.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn sync_dialect_rules_and_register_overrides() {
        let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
        assert_eq!(
            SyncDialectRule::from_dialect_config(&iso),
            SyncDialectRule::Cobol2002
        );
        let mut ignored_cfg = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = ignored_cfg.feature_rules.insert(
            coblang_diag::FeatureRuleKey::SynchronizedClause,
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
        let _ignored = cfg.custom_registers.insert(String::from("MY-REG"));
        let _ignored = cfg.disabled_registers.insert(String::from("RETURN-CODE"));
        let (_, msgs_ibm) = solve_src(src, &cfg);
        assert!(
            msgs_ibm
                .iter()
                .any(|m| m.contains("redefinition of `MY-REG`"))
        );
        let _ignored = solve_src(src, &iso);
        let _ignored = solve_src(src, &mf_no);
    }

    /// Exercises `OCCURS`, `ODO`, `ODOSLIDE`, `OCCURS UNBOUNDED`, and `INDEXED BY` diagnostics.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn occurs_odo_odoslide_and_unbounded_rules() {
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
        let (out_gnu, msgs_gnu) = solve_src(src, &gnu);
        assert!(!out_gnu.dynamic_length_items.is_empty());
        assert!(msgs_gnu.iter().any(|m| m.contains("LINKAGE SECTION")));
        assert!(msgs_gnu.iter().any(|m| m.contains("elementary integer")));
        assert!(msgs_gnu.iter().any(|m| m.contains("INDEXED")));

        let mut slide = DialectConfig::for_dialect(Dialect::Gnu);
        slide.odo_slide = coblang_diag::OdoSlidePolicy::SlideVariablyLocated;
        let (_, msgs_slide) = solve_src(src, &slide);
        assert!(
            msgs_slide
                .iter()
                .any(|m| m.contains("does not have a fixed location"))
        );
    }

    /// Exercises `REDEFINES`, IBM pointer promotion, `66 RENAMES`, `VALUE` tables, and implicit `PICTURE` inference.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn redefines_renames_value_and_implicit_picture() {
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
        let (_, msgs_ibm) = solve_src(src, &ibm);
        assert!(msgs_ibm.iter().any(|m| m.contains("implicit picture")));
        assert!(msgs_ibm.iter().any(|m| m.contains("REDEFINES")));
        assert!(
            msgs_ibm
                .iter()
                .any(|m| m.contains("RENAMES") || m.contains("THRU"))
        );
    }

    /// Exercises `TYPEDEF`, `TYPE`, `SAME AS`, `IS SPECIAL-NAMES CRT STATUS`, and non-matching level hierarchies.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn typedef_same_as_crt_status_and_level_hierarchy() {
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
        let _ignored = strict_iso.feature_rules.insert(
            coblang_diag::FeatureRuleKey::SameAsClause,
            FeatureDisposition::Unconformable,
        );
        let (_, msgs_iso) = solve_src(src, &strict_iso);
        assert!(msgs_iso.iter().any(|m| m.contains("TYPEDEF")));
        assert!(msgs_iso.iter().any(|m| m.contains("SAME AS")));
        assert!(msgs_iso.iter().any(|m| m.contains("CRT STATUS")));
        assert!(msgs_iso.iter().any(|m| m.contains("no previous data item")));

        let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
        let _ignored = solve_src(src, &c23);
        let ibm = DialectConfig::for_dialect(Dialect::Ibm);
        let _ignored = solve_src(src, &ibm);
    }

    /// Exercises `66 RENAMES` spanning pointer/ODO/88/78, `88` literal capacity warnings, and `VALUES ARE` / `OCCURS` relaxations.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn renames_88_capacity_and_relaxed_occurs_values() {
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
        let _ignored = warn_occ.feature_rules.insert(
            coblang_diag::FeatureRuleKey::TopLevelOccursClause,
            FeatureDisposition::Warning,
        );
        let (_, msgs_iso) = solve_src(src, &warn_occ);
        assert!(msgs_iso.iter().any(|m| m.contains("POINTER")));
        assert!(msgs_iso.iter().any(|m| m.contains("OCCURS DEPENDING")));
        assert!(msgs_iso.iter().any(|m| m.contains("condition-name")));
        assert!(msgs_iso.iter().any(|m| m.contains("constant")));
        assert!(msgs_iso.iter().any(|m| m.contains("VALUES ARE")));

        let mut relaxed = DialectConfig::for_dialect(Dialect::Gnu);
        relaxed.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        relaxed.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
        let _ignored = solve_src(src, &relaxed);
    }

    /// Exercises empty `PIC.`, `78 ... GLOBAL` constants, and negative/positive constant `PICTURE` factors.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn empty_pic_global_78_and_signed_pic_constants() {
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
        let (_, msgs) = solve_src(src, &gnu);
        assert!(
            msgs.iter()
                .any(|m| m.contains("is not an unsigned positive integer"))
        );
    }

    /// Verifies `SyncDialectRule` wide-binary alignment caps on 64-bit and 32-bit pointer models.
    ///
    /// # Panics
    ///
    /// Panics if any alignment assertion fails.
    fn assert_sync_dialect_rule_alignments() {
        let mut ibm_ok = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = ibm_ok.feature_rules.insert(
            coblang_diag::FeatureRuleKey::IbmSync,
            FeatureDisposition::Ok,
        );
        assert_eq!(
            SyncDialectRule::from_dialect_config(&ibm_ok),
            SyncDialectRule::IbmDefault
        );
        let wide_bin = HirType::BinaryInt {
            byte_width: 16,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::BigEndian,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        assert_eq!(
            SyncDialectRule::Cobol2002.alignment_for_item(SyncAlignment::SyncLeft, None, &wide_bin),
            8
        );
        assert_eq!(
            SyncDialectRule::Cobol2002.alignment_for_item_with_ptr_width(
                SyncAlignment::SyncLeft,
                None,
                &wide_bin,
                coblang_common::PointerByteWidth::Bytes4,
            ),
            4
        );
    }

    /// Exercises `ibm-sync: ok`, 16-byte `MicroFocus` sync cap, unallocated scopes, `SYNC` on `OCCURS` groups, and non-root `ExpansionId`.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn sync_scope_and_precheck_edge_branches() {
        assert_sync_dialect_rule_alignments();

        let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TSCP.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1 LINAGE IS 10 LINES.
01 F1-REC PIC X(4).
WORKING-STORAGE SECTION.
01 G-OCC-S.
   05 SUB-S OCCURS 2 SYNC.
      10 S-W PIC S9(4) COMP.
01 S-LR PIC X SYNC LEFT.
PROCEDURE DIVISION.
    STOP RUN.
";
        let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
        let (_, msgs_iso) = solve_src(src, &iso);
        assert_eq!(msgs_iso, Vec::<String>::new());
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let (_, msgs_gnu) = solve_src(src, &gnu);
        assert!(
            msgs_gnu
                .iter()
                .any(|m| m.contains("SYNCHRONIZED LEFT/RIGHT"))
        );

        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
        let mut data = parse_data_for_test(src, &gnu, &mut interner, &mut sink);
        let mut symtab = SymbolTable::default();
        let _ignored = solve_data_division(
            &data,
            ScopeId::new(999),
            PictureContext::default(),
            &gnu,
            &mut symtab,
            &mut interner,
            &mut sink,
        );
        for first in data.working_storage.iter_mut().take(1) {
            first.level = LevelNumber::Hierarchy(5);
            first.span.expansion_id = coblang_common::ExpansionId::new(1);
        }
        let real_scope = symtab.create_scope(None);
        let _ignored = solve_data_division(
            &data,
            real_scope,
            PictureContext::default(),
            &gnu,
            &mut symtab,
            &mut interner,
            &mut sink,
        );
    }

    /// Exercises subordinate `TYPEDEF`/`SAME AS` instantiations, `TYPEDEF` with `88` & overrides, and `GLOBAL` `SAME AS`.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn typedef_and_same_as_subordinate_and_clause_branches() {
        let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TTSA.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT FG ASSIGN TO 'fg.dat'.
DATA DIVISION.
FILE SECTION.
FD FG GLOBAL.
01 FG-REC.
   05 FG-BASE PIC X(2).
   05 FG-SA SAME AS FG-BASE.
WORKING-STORAGE SECTION.
01 FILLER IS TYPEDEF PIC X.
01 T-PAIR IS TYPEDEF.
   05 TP-A PIC X(2).
01 T-FLG IS TYPEDEF PIC X.
   88 TF-YES VALUE 'Y'.
01 R-ANCHOR PIC XX.
01 INST-OVR REDEFINES R-ANCHOR TYPE T-FLG OCCURS 2 VALUE 'YY'.
01 GRP-WRAP.
   05 SUB-TI TYPE T-PAIR.
   05 SUB-SA SAME AS FG-BASE.
77 IND-SA SAME AS FG-BASE.
01 SA-GLB GLOBAL SAME AS FG-BASE.
01 SA-QUAL SAME AS TP-A OF SUB-TI.
01 SA-UNDEF SAME AS NO-SUCH-TARGET.
01 SA-U SAME AS FG-BASE USAGE COMP.
01 SA-O SAME AS FG-BASE OCCURS 2.
01 SA-V SAME AS FG-BASE VALUE 'AB'.
PROCEDURE DIVISION.
    STOP RUN.
";
        let mut rel = DialectConfig::for_dialect(Dialect::Gnu);
        rel.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
        let _ignored = rel.feature_rules.insert(
            coblang_diag::FeatureRuleKey::SameAsClause,
            FeatureDisposition::Unconformable,
        );
        let (_, msgs) = solve_src(src, &rel);
        assert!(msgs.iter().any(|m| m.contains("illegal combination")));

        let orphan_src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TORPH.
DATA DIVISION.
WORKING-STORAGE SECTION.
05 ORPH-A.
   10 ORPH-B PIC X.
03 ORPH-C PIC X.
PROCEDURE DIVISION.
    STOP RUN.
";
        let _ignored = solve_src(orphan_src, &rel);
    }

    /// Exercises `CRT STATUS` group/length checks, group `USAGE`/`SIGN` inheritance, strict IBM `TALLY`, `EXTERNAL VALUE`, and duplicate qualifiers.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn crt_status_inherited_sign_tally_and_dup_branches() {
        let sp = SourceSpan::new(
            coblang_common::FileId::new(0),
            ByteOffset::ZERO,
            coblang_common::ByteLength::new(1),
            coblang_common::ExpansionId::ROOT,
        );
        let mut d_sink = DiagnosticSink::new(WarningPolicy::new(), 32);
        validate_crt_status_item_type_named(
            None,
            &HirType::Group {
                static_byte_len: 4,
                odo_presence: DynamicOdoPresence::StaticSize,
            },
            sp,
            &mut d_sink,
        );
        validate_crt_status_item_type_named(
            Some("CRT-GRP"),
            &HirType::Group {
                static_byte_len: 5,
                odo_presence: DynamicOdoPresence::StaticSize,
            },
            sp,
            &mut d_sink,
        );
        assert_eq!(d_sink.diagnostics().len(), 1);

        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TCRT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 TALLY PIC 99.
01 CRT-OK PIC X(4) IS SPECIAL-NAMES CRT STATUS.
01 EXT-VAL PIC X(4) EXTERNAL VALUE "ABCD".
01 G-COMP USAGE COMP.
   05 GC-CH PIC X(4).
01 G-DISP USAGE DISPLAY.
   05 GD-CH PIC X(4).
01 G-SIGN SIGN IS LEADING SEPARATE.
   05 GS-S PIC S99.
   05 GS-U PIC 99.
   05 GS-X PIC XX.
01 G-ANC.
   05 G-ANC PIC X.
01 SHARED-NM PIC X.
01 G-BIG-VAL VALUE "ABCDEF".
   05 GBV-C PIC XX.
01 N1 PIC 99.
01 R-GRP-BASE PIC X(10).
01 R-GRP-ODO REDEFINES R-GRP-BASE OCCURS 1 TO 2 DEPENDING ON N1.
   05 RGO-C PIC X.
01 TBL-SINGLE.
   05 TS-EL PIC 99 OCCURS 2 VALUES ARE 10.
LOCAL-STORAGE SECTION.
01 SHARED-NM PIC X.
PROCEDURE DIVISION.
    STOP RUN.
"#;
        let mut ibm_strict = DialectConfig::for_dialect(Dialect::Ibm);
        ibm_strict.relaxed_syntax = RelaxedSyntaxMode::Strict;
        let (_, msgs) = solve_src(src, &ibm_strict);
        assert!(msgs.iter().any(|m| m.contains("TALLY")));
        assert!(msgs.iter().any(|m| m.contains("group `USAGE` ignored")));
        assert!(msgs.iter().any(|m| m.contains("exceeds group size")));
    }

    /// Exercises `REDEFINES` interventions/external, `OCCURS` relaxations/nested `ODO`, and `66 RENAMES` anchor/table/order checks.
    #[test]
    fn redefines_occurs_and_renames_edge_branches() {
        let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. TROR.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN TO 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1.
01 F-DUP-66 PIC XX.
WORKING-STORAGE SECTION.
66 ORPH-66 RENAMES F-DUP-66.
01 EXT-B PIC XX EXTERNAL.
01 EXT-R REDEFINES EXT-B PIC X(4) EXTERNAL.
01 W-A PIC XX.
77 W-77 PIC X.
01 W-RA REDEFINES W-A PIC XX.
01 W-INT1 PIC XX.
01 W-INT2 PIC XX.
01 W-RINT REDEFINES W-INT1 PIC XX.
01 N1 PIC 99.
01 N2 PIC 99.
01 G-OCC-EDGES.
   05 O-NO-TO OCCURS 4 DEPENDING ON N1 PIC X.
   05 O-TO-ONLY OCCURS 1 TO 4 PIC X.
   05 O-EQ OCCURS 3 TO 3 DEPENDING ON N1 PIC X.
   05 O-OUTER OCCURS 1 TO 3 DEPENDING ON N1.
      10 O-IN-GRP OCCURS 1 TO 2 DEPENDING ON N2.
         15 OIG-C PIC X.
      10 O-IN-EL OCCURS 1 TO 2 DEPENDING ON N2 PIC X.
01 REC-1.
   05 R1-F PIC XX.
   88 R1-C88 VALUE 'AA'.
66 R1-F RENAMES R1-F.
66 F-DUP-66 RENAMES R1-F.
66 R-QUAL RENAMES R1-F OF REC-1.
01 REC-2.
   05 R2-A PIC XX.
   05 R2-B PIC XX.
   05 R2-RA REDEFINES R2-A PIC XX.
   05 R2-GRP.
      10 R2-SUB PIC X.
   05 R2-TBL OCCURS 2 PIC X.
66 R-WRONG-ANC RENAMES R1-F.
66 R-XREC RENAMES R2-A THRU R1-F OF REC-1.
66 R-FROM-OCC RENAMES R2-TBL.
66 R-THRU-OCC RENAMES R2-A THRU R2-TBL.
66 R-SUB-THRU RENAMES R2-GRP THRU R2-SUB.
66 R-REDEF-ORD RENAMES R2-B THRU R2-RA.
66 R-THRU-88 RENAMES R2-A THRU R1-C88.
LINKAGE SECTION.
01 LK-A PIC XX.
01 LK-T OCCURS 2 INDEXED BY IX-LK PIC X.
01 LK-RA REDEFINES LK-A PIC XX.
PROCEDURE DIVISION.
    STOP RUN.
";
        let mut iso_rel = DialectConfig::for_dialect(Dialect::Cobol2014);
        iso_rel.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        let _ignored = solve_src(src, &iso_rel);
        let iso_std = DialectConfig::for_dialect(Dialect::Cobol2014);
        let _ignored = solve_src(src, &iso_std);

        let mut gnu_complex = DialectConfig::for_dialect(Dialect::Gnu);
        gnu_complex.complex_odo = OdoComplexity::ComplexAllowed;
        let _ignored = solve_src(src, &gnu_complex);
        gnu_complex.odo_slide = coblang_diag::OdoSlidePolicy::SlideVariablyLocated;
        let _ignored = solve_src(src, &gnu_complex);

        let mut mf_complex = DialectConfig::for_dialect(Dialect::MicroFocus);
        mf_complex.complex_odo = OdoComplexity::ComplexAllowed;
        let _ignored = solve_src(src, &mf_complex);
    }

    /// Exercises `VALUE` domain/redefines/dialect branches, `ODOSLIDE` candidate filters, qualified `OCCURS KEY`s, and `PIC` constant expressions.
    #[test]
    fn value_odoslide_keys_and_pic_const_branches() {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TVOKP.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-STR VALUE "TXT".
78 K-FRAC VALUE 1.5.
01 C-SNUM PIC S99.
   88 CN-NI VALUE -5.
   88 CN-ND VALUE -1.2.
01 C-PAD PIC XX.
   88 CP-SP VALUE "AB   ".
01 RB PIC XX.
01 RF REDEFINES RB.
   05 FILLER PIC XX VALUE "AB".
   05 RF-NM PIC XX VALUE "CD".
01 PLURAL-DEF PIC 99 VALUES ARE 12.
01 ALP-SP PIC AA VALUE SPACES.
01 ALP-ZR PIC AA VALUE ZEROS.
01 NAT-OVF PIC N(1) USAGE NATIONAL VALUE N"ABCD".
01 NED-STR PIC Z9.99 VALUE "12345678".
01 NED-NUM PIC Z9.99 VALUE 12.
01 N1 PIC 99.
01 G-SLIDE.
   05 S-ANC.
      10 S-RB PIC XX.
      10 S-RA REDEFINES S-RB PIC XX.
      10 S-ST PIC XX.
      10 S-IXT OCCURS 2 INDEXED BY IX-SL PIC X.
      10 N-FIXED PIC 99.
      10 S-ODO1 OCCURS 1 TO 2 DEPENDING ON N1 PIC X.
      10 N-VAR PIC 99.
      10 S-ODO2 OCCURS 1 TO 2 DEPENDING ON N-FIXED PIC X.
      10 S-ODO3 OCCURS 1 TO 2 DEPENDING ON N-VAR PIC X.
01 G-KEYS.
   05 T-K1 OCCURS 2 ASCENDING KEY IS K-LEAF OF T-K1, K-LEAF OF NO-GRP, K-SUBT INDEXED BY IX-D IX-D.
      10 SUB-K.
         15 K-LEAF PIC X.
      10 K-SUBT OCCURS 2 PIC X.
   05 FILLER OCCURS 2 INDEXED BY IX-UQ.
      10 F1-C PIC X.
   05 FILLER OCCURS 2 INDEXED BY IX-UQ.
      10 F2-C PIC X.
01 P-EMPTY PIC X().
01 P-UNRES PIC X(NO-SUCH-K).
01 P-UPLUS PIC X(+3).
01 P-KSTR PIC X(K-STR).
01 P-KFRAC PIC X(K-FRAC).
LINKAGE SECTION.
01 LK-UNB.
   05 LU-CNT PIC 99.
   05 LU-TBL OCCURS 0 TO UNBOUNDED DEPENDING ON LU-CNT PIC 99 VALUES ARE 1 2.
PROCEDURE DIVISION.
    STOP RUN.
"#;
        let mut c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
        c23.odo_slide = coblang_diag::OdoSlidePolicy::SlideVariablyLocated;
        let _ignored = solve_src(src, &c23);

        let def_d = DialectConfig::for_dialect(Dialect::Default);
        let _ignored = solve_src(src, &def_d);
        let mf_d = DialectConfig::for_dialect(Dialect::MicroFocus);
        let _ignored = solve_src(src, &mf_d);

        let mut ok_rv = DialectConfig::for_dialect(Dialect::Cobol2014);
        ok_rv.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
        let _ignored = solve_src(src, &ok_rv);
        let _ignored = ok_rv.feature_rules.insert(
            coblang_diag::FeatureRuleKey::RedefinesWithValue,
            FeatureDisposition::Ok,
        );
        let _ignored = solve_src(src, &ok_rv);

        let c85_std = DialectConfig::for_dialect(Dialect::Cobol85);
        let _ignored = solve_src(src, &c85_std);
        let mut c85_rel = DialectConfig::for_dialect(Dialect::Cobol85);
        c85_rel.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        let _ignored = solve_src(src, &c85_rel);
    }

    /// Exercises synthetic AST invariants in `build_entry_hir_type`, `resolve_occurs_key_list`, and `eval_pic_const_expr`.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn synthetic_const_residency_empty_key_and_pic_expr_branches() {
        let mut interner = SymbolInterner::new();
        let mut symtab = SymbolTable::default();
        let scope = symtab.create_scope(None);
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let sp = SourceSpan::new(
            coblang_common::FileId::new(0),
            ByteOffset::ZERO,
            coblang_common::ByteLength::new(1),
            coblang_common::ExpansionId::ROOT,
        );
        let mini = "IDENTIFICATION DIVISION.\nPROGRAM-ID. T.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 SYN-CONST CONSTANT 5.\n";
        let const_entries =
            parse_data_for_test(mini, &dcfg, &mut interner, &mut sink).working_storage;

        let neg_txt = lsym(&mut interner, "-3");
        let neg_sym = lsym(&mut interner, "K-EMB-NEG");
        symtab.insert_symbol(
            scope,
            neg_sym,
            SymbolCandidate {
                target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                    text: neg_txt,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                }),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        let neg_dec_txt = lsym(&mut interner, "5");
        let neg_dec_sym = lsym(&mut interner, "K-EXP-NEG");
        symtab.insert_symbol(
            scope,
            neg_dec_sym,
            SymbolCandidate {
                target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                    text: neg_dec_txt,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::Negative,
                }),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        let mut ctx = SectionLayoutCtx {
            scope,
            section: HirStorageSection::WorkingStorage,
            file_qual: None,
            inherited_global: GlobalVisibility::Local,
            pic_ctx: PictureContext::default(),
            dialect: &dcfg,
            symtab: &mut symtab,
            interner: &mut interner,
            sink: &mut sink,
        };
        assert_eq!(eval_pic_const_expr("   ", &ctx), None);
        assert_eq!(eval_pic_const_expr("+4", &ctx), Some(4));
        assert_eq!(eval_pic_const_expr("K-EMB-NEG + 2 * 3", &ctx), Some(3));
        assert_eq!(eval_pic_const_expr("K-EXP-NEG", &ctx), Some(-5));

        for entry in &const_entries {
            let _ignored = build_entry_hir_type(entry, EntryKind::Elementary, None, None, &mut ctx);
        }
        let specs = vec![coblang_syntax::ast::OccursKeySpec {
            order: KeyOrder::Descending,
            keys: vec![Vec::new()],
        }];
        let table_keys = resolve_occurs_key_list(
            &[],
            DataItemId::new(0),
            &specs,
            &[],
            sp,
            ctx.interner,
            ctx.sink,
        );
        assert_eq!(table_keys, Vec::<HirTableKey>::new());
    }

    /// Exercises `SyncDialectRule` variants, `atom_to_hir_const`, and `SAME AS` subordinate/redefines cloning.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn sync_atom_const_and_same_as_closure() {
        let _ignored = solve_src("", &DialectConfig::for_dialect(Dialect::Gnu));
        let b1 = HirType::BinaryInt {
            byte_width: 1,
            digits: DigitCount::ONE,
            scale: ScaleFactor::ZERO,
            sign: Signedness::Unsigned,
            endian: BinaryEndianness::BigEndian,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        let f16 = HirType::FloatDecimal {
            width: coblang_hir::FloatDecimalWidth::Decimal128,
        };
        let nat = HirType::National {
            char_len: 2,
            justified: coblang_hir::JustifiedSpec::Left,
        };
        let nat_ed = HirType::NationalEdited {
            char_len: 2,
            edit_ops: Vec::new(),
        };
        let alp = HirType::Alphanumeric {
            byte_len: 2,
            justified: coblang_hir::JustifiedSpec::Left,
        };
        assert_eq!(
            SyncDialectRule::Cobol2002.alignment_for_item(
                SyncAlignment::SyncLeft,
                Some(&UsageKind::CompX),
                &alp,
            ),
            1
        );
        for rule in [
            SyncDialectRule::MicroFocus,
            SyncDialectRule::IbmDefault,
            SyncDialectRule::Cobol2002,
        ] {
            let _ignored = rule.alignment_for_item(SyncAlignment::SyncLeft, None, &b1);
            let _ignored = rule.alignment_for_item(SyncAlignment::SyncLeft, None, &f16);
            assert_eq!(
                rule.alignment_for_item(SyncAlignment::SyncLeft, None, &nat),
                2
            );
            assert_eq!(
                rule.alignment_for_item(SyncAlignment::SyncLeft, None, &nat_ed),
                2
            );
            let _ignored = rule.alignment_for_item(SyncAlignment::SyncLeft, None, &alp);
        }

        let mut interner = SymbolInterner::new();
        let s1 = lsym(&mut interner, "10");
        let mut symtab = SymbolTable::default();
        let sc = symtab.create_scope(None);
        symtab.insert_symbol(
            sc,
            s1,
            SymbolCandidate {
                target: ResolvedSymbol::Constant(HirConstValue::Bytes(vec![b'X'])),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        let s_unres = lsym(&mut interner, "UNRES");
        for atom in [
            ValueAtom::String {
                bytes: vec![b'A'],
                prefix: coblang_syntax::StringPrefix::Plain,
            },
            ValueAtom::Integer(s1),
            ValueAtom::Decimal {
                digits: s1,
                scale: ScaleFactor::ZERO,
                sign: coblang_syntax::LiteralSign::Unsigned,
            },
            ValueAtom::Decimal {
                digits: s1,
                scale: ScaleFactor::ZERO,
                sign: coblang_syntax::LiteralSign::Positive,
            },
            ValueAtom::Decimal {
                digits: s1,
                scale: ScaleFactor::ZERO,
                sign: coblang_syntax::LiteralSign::Negative,
            },
            ValueAtom::Float(s1),
            ValueAtom::Figurative(FigurativeValue::Zero),
            ValueAtom::Figurative(FigurativeValue::Space),
            ValueAtom::Figurative(FigurativeValue::HighValue),
            ValueAtom::Figurative(FigurativeValue::LowValue),
            ValueAtom::Figurative(FigurativeValue::Quote),
            ValueAtom::Figurative(FigurativeValue::Null),
            ValueAtom::Figurative(FigurativeValue::All(vec![b'*'])),
            ValueAtom::Identifier(s1),
            ValueAtom::Identifier(s_unres),
        ] {
            let _ignored = atom_to_hir_const(&atom, sc, &symtab);
        }
    }

    /// Exercises `SAME AS` hierarchy cloning, `REDEFINES` `OCCURS`/`BASED`/`ANY LENGTH`, and `RENAMES` dialect rules.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn same_as_redefines_and_renames_closure() {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TSAREC.
ENVIRONMENT DIVISION. INPUT-OUTPUT SECTION.
FILE-CONTROL. SELECT F1 ASSIGN TO 'f1.dat'.
DATA DIVISION. FILE SECTION.
FD F1.
01 F1-REC.
   05 F1-CHILD PIC XX.
   05 F1-SUB-REDEF REDEFINES F1-CHILD PIC XX.
   05 F1-SA SAME AS F1-REC.
01 F1-REDEF REDEFINES F1-REC PIC XX.
WORKING-STORAGE SECTION.
01 FILLER VALUE "IMP".
01 DUP-SIB PIC X.
01 DUP-SIB PIC X.
77 W-BASED-77 PIC X BASED.
01 G-NEST.
   05 GN-1.
      10 GN-1A.
         15 GN-LEAF PIC X.
   05 GN-2 PIC X.
01 G-OCC-DEEP.
   05 SUB-D OCCURS 2 SYNC.
      10 D-SUBGRP.
         15 D-LEAF PIC S9(4) COMP SYNC.
      10 D-AFTER PIC X.
      88 D-A88 VALUE 'X'.
   05 SUB-VAL-GRP OCCURS 2 VALUE "ABCD".
      10 SVG-CH PIC XX.
01 W-ORIG PIC XX.
01 W-BASED PIC XX BASED.
01 W-REDEF-ORIG REDEFINES W-ORIG PIC XX.
01 R-AFTER-PIC PIC XX REDEFINES W-ORIG.
01 R-MISSING REDEFINES NO-SUCH-ORIG PIC X.
01 G-MISM.
   05 MM-5 PIC XX.
   03 MM-3 REDEFINES MM-5 PIC XX.
01 G-OCC-REDEF.
   05 T-OCC OCCURS 2 PIC X.
   05 R-OCC REDEFINES T-OCC PIC XX.
01 C-A PIC X.
01 C-B REDEFINES C-A PIC X.
01 C-C REDEFINES C-B PIC X.
01 SA-SRC EXTERNAL.
   02 SA-LEAF PIC X(4).
   02 SA-RLEAF REDEFINES SA-LEAF PIC 9(4).
   02 FILLER.
      05 FILLER PIC X.
   02 SA-SUB.
      05 SA-DEEP PIC 9999.
01 SA-PRE88 SAME AS SA-LEAF.
   88 SA-OK88 VALUE 'ABCD'.
01 SA-PRE78 SAME AS SA-LEAF.
   78 SA-OK78 VALUE 2.
01 SA-BAD-SUB SAME AS SA-SRC.
   05 SA-ILL-1 PIC 9999.
   88 SA-ILL-88 VALUE 1.
   78 SA-ILL-78 VALUE 2.
   05 SA-ILL-2 PIC 9999.
01 SA-CLONE SAME AS SA-SUB.
01 SA-WRAP.
   05 FILLER SAME AS SA-SUB.
   05 SA-M1 PIC X.
   05 SA-M2 REDEFINES SA-M1 SAME AS SA-SRC.
   05 SA-M3 REDEFINES SA-M2 SAME AS SA-LEAF.
66 REN-01 RENAMES SA-CLONE.
LINKAGE SECTION.
01 LK-ANY PIC X ANY LENGTH.
01 LK-RANY REDEFINES LK-ANY PIC X.
PROCEDURE DIVISION. STOP RUN.
"#;
        let mut ignored_sync = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = ignored_sync.feature_rules.insert(
            coblang_diag::FeatureRuleKey::SynchronizedClause,
            FeatureDisposition::Ignore,
        );
        let _ignored = ignored_sync.feature_rules.insert(
            coblang_diag::FeatureRuleKey::RenamesUncommonLevels,
            FeatureDisposition::Warning,
        );
        let (_, msgs_w) = solve_src(src, &ignored_sync);
        assert!(msgs_w.iter().any(|m| m.contains("OCCURS")));
        assert!(msgs_w.iter().any(|m| m.contains("RENAMES")));

        let _ignored = solve_src(src, &DialectConfig::for_dialect(Dialect::Cobol2014));
        let mut ok_ren = DialectConfig::for_dialect(Dialect::MicroFocus);
        let _ignored = ok_ren.feature_rules.insert(
            coblang_diag::FeatureRuleKey::RenamesUncommonLevels,
            FeatureDisposition::Ok,
        );
        let _ignored = ok_ren.feature_rules.insert(
            coblang_diag::FeatureRuleKey::FreeRedefinesPosition,
            FeatureDisposition::Ok,
        );
        let (_, msgs_mf) = solve_src(src, &ok_ren);
        assert!(msgs_mf.iter().any(|m| m.contains("SAME AS")));
    }

    /// Exercises `OCCURS`, `ODO`, `CRT STATUS`, `BASED`/`EXTERNAL` levels, and `INDEXED BY` warnings.
    #[test]
    fn occurs_odo_crt_status_and_section_edges() {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TOCCSEC.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CRT STATUS IS CRT-OK4.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F85 ASSIGN TO 'f85.dat'.
DATA DIVISION.
FILE SECTION.
FD F85.
01 F85-REC PIC XX VALUE "AB".
WORKING-STORAGE SECTION.
01 CRT-OK4 PIC 9(4) IS SPECIAL-NAMES CRT STATUS.
01 DUP-PIC PIC X PIC X.
01 GRP-WITH-PIC PIC X.
   05 GWP-C PIC X.
01 EXP-SIGN PIC S99 SIGN IS LEADING SEPARATE.
01 G-BE-ERR.
   05 SUB-BASED PIC X BASED.
   05 SUB-EXT PIC X EXTERNAL.
01 FILLER EXTERNAL PIC X.
01 EXT-AL PIC X EXTERNAL AS "EXT_ALIAS_1".
01 N1 PIC 99.
01 RB-ODO PIC X(4).
01 RE-ODO REDEFINES RB-ODO OCCURS 1 TO 2 DEPENDING ON N1 PIC X.
01 G-VODO.
   05 V-ODO.
      10 V-SUB OCCURS 1 TO 2 DEPENDING ON N1 PIC X.
   05 V-R REDEFINES V-ODO PIC XX.
01 G-SR.
   05 SR-A PIC X(4).
   05 SR-SM REDEFINES SR-A.
      10 SRSM-C PIC X.
   05 SR-LG REDEFINES SR-A.
      10 SRLG-C PIC X(6).
01 IBM-ARR OCCURS 2 PIC S9(9) COMP.
01 IBM-PR REDEFINES IBM-ARR USAGE POINTER.
01 IBM-X4 PIC X(4).
01 IBM-PX REDEFINES IBM-X4 USAGE POINTER.
01 G-OCC0.
   05 T-ZERO OCCURS 0 PIC X.
   05 T-IO OCCURS 2 INDEXED BY IX-ORD ASCENDING KEY IS IO-K.
      10 IO-K PIC X.
   05 TV-UNDEF PIC 99 OCCURS 2 VALUES ARE NO-C1 NO-C2.
   05 N-TBL OCCURS 2 PIC 99.
   05 D-TBL OCCURS 1 TO 2 DEPENDING ON N-TBL PIC X.
   05 D-UNRES OCCURS 1 TO 2 DEPENDING ON NO-ODO-SYM PIC X.
01 PRE-IX PIC X.
01 G-IXW.
   05 T-IXW OCCURS 2 INDEXED BY PRE-IX PIC X.
LINKAGE SECTION.
01 LK-U.
   05 LKU-N PIC 99.
   05 LKU-E OCCURS 0 TO UNBOUNDED DEPENDING ON LKU-N INDEXED BY IX-UE PIC X.
   05 LKU-G OCCURS 0 TO UNBOUNDED DEPENDING ON LKU-N INDEXED BY IX-UG.
      10 LKUG-C PIC X.
PROCEDURE DIVISION.
    STOP RUN.
"#;
        let mut gnu_rel = DialectConfig::for_dialect(Dialect::Gnu);
        gnu_rel.explicit_relax_syntax = coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
        let _ignored = solve_src(src, &gnu_rel);
        let _ignored = solve_src(src, &DialectConfig::for_dialect(Dialect::Ibm));
        let _ignored = solve_src(src, &DialectConfig::for_dialect(Dialect::Cobol85));
        let _ignored = solve_src(src, &DialectConfig::for_dialect(Dialect::Default));
    }

    /// Exercises `VALUE` domain/fit/range checks, binary widths, and level-`77` follower transitions.
    #[test]
    fn value_domains_binary_widths_and_77_followers() {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. TVALFIT.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 K-STR-OK VALUE "AB".
78 K-NUM-OK VALUE 12.
01 BWZ-VAL PIC 99 BLANK WHEN ZERO VALUE 12.
01 NAT-NUM PIC N(2) USAGE NATIONAL VALUE 12.
01 NAT-STR PIC N(2) USAGE NATIONAL VALUE "AB".
01 NAT-FIG PIC N(2) USAGE NATIONAL VALUE SPACES.
01 NED-FIG PIC Z9.99 VALUE ZERO.
01 NED-FIT PIC Z9.99 VALUE " 1.23".
01 EL-THRU PIC 99 VALUE 1 THRU 5.
01 EL-MULTI PIC 99 VALUES ARE 1 2.
01 ID-VAL PIC XX VALUE K-STR-OK.
01 PTR-VAL USAGE POINTER VALUE NULL.
01 NUM-STR PIC 99 VALUE "AB".
01 NUM-SP PIC 99 VALUE SPACES.
01 NUM-ZR PIC 99 VALUE ZERO.
01 UNSIGN-I PIC 99 VALUE +5.
01 UNSIGN-D PIC 99V9 VALUE +1.2.
01 UNSIGN-P3 PIC 99 COMP-3 VALUE +5.
01 FLOAT-V USAGE COMP-1 VALUE +1.5.
01 NUM-ID PIC 99 VALUE K-NUM-OK.
01 ALP-OK PIC AA VALUE "AB".
01 ALP-BAD PIC AA VALUE "A1".
01 B-TRUNC PIC 9(4) COMP VALUE 10.
01 B-W3 PIC 9(6) COMP-5 VALUE 10.
01 B-W4 PIC 9(9) COMP-5 VALUE 10.
01 B-W6 PIC 9(12) COMP-5 VALUE 10.
01 B-W8 PIC 9(18) COMP-5 VALUE 10.
01 B-W16 PIC 9(30) COMP-5 VALUE 10.
01 C88-HOST PIC XX.
   88 C88-STR-BAD VALUE "Z" THRU "A".
   88 C88-STR-OK VALUE "A" THRU "Z".
   88 C88-UNRES VALUE NO-C88-ID.
01 C88-NHOST PIC 99.
   88 C88-INT-BAD VALUE 9 THRU 2.
   88 C88-INT-OK VALUE 2 THRU 9.
01 FILLER PIC X.
   88 C88-ON-FILLER VALUE "X".
01 SAME-GRP.
   05 SAME-GRP PIC X.
      88 C88-SAME-P VALUE "X".
77 IND-BEFORE-88 PIC X.
   88 IND-88 VALUE "A".
77 IND-BEFORE-77 PIC X.
77 IND-BEFORE-66 PIC X.
66 REN-UNDEF RENAMES NO-SUCH-REN.
77 IND-LAST PIC X.
PROCEDURE DIVISION.
    STOP RUN.
"#;
        let mut gnu = DialectConfig::for_dialect(Dialect::Gnu);
        gnu.binary_size = BinarySizePolicy::OneToEight;
        let _ignored = solve_src(src, &gnu);
    }

    /// Builds a minimal synthetic [`DataEntry`] at `lvl` and `name` for AST guard unit tests.
    ///
    /// # Arguments
    ///
    /// * `lvl` - Entry [`LevelNumber`].
    /// * `name` - Entry [`DataEntryName`].
    /// * `sp` - Synthetic [`SourceSpan`].
    fn mk_syn_entry(lvl: LevelNumber, name: DataEntryName, sp: SourceSpan) -> DataEntry {
        DataEntry {
            level: lvl,
            name,
            redefines: None,
            renames: None,
            picture: None,
            usage: None,
            sign: None,
            occurs: None,
            sync: SyncAlignment::Unsynchronized,
            justified: JustificationMode::StandardLeft,
            blank_when_zero: BlankWhenZeroMode::Normal,
            value: None,
            flags: coblang_syntax::ast::StorageLinkageFlags::default(),
            clause_counts: coblang_syntax::ast::DataClauseCounts::default(),
            span: sp,
        }
    }

    /// Exercises synthetic AST error guards on `88` conditions and `VALIDATE` role entries.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn synthetic_88_and_validate_guards() {
        let mut interner = SymbolInterner::new();
        let sp = SourceSpan::new(
            coblang_common::FileId::new(0),
            ByteOffset::ZERO,
            coblang_common::ByteLength::new(1),
            coblang_common::ExpansionId::ROOT,
        );
        let pic_99 = lsym(&mut interner, "99");
        let s_a = lsym(&mut interner, "SYN-A");
        let s_b = lsym(&mut interner, "SYN-B");
        let bad_int = lsym(&mut interner, "1A");
        let occ_min = OccursClause {
            min: 1,
            max: OccursUpperBound::Bounded(2),
            depending_on: Some(Vec::new()),
            keys: Vec::new(),
            indexed_by: Vec::new(),
            meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
            span: sp,
        };
        let val_1 = ValueClause {
            values: vec![coblang_syntax::ast::ValueRange {
                low: ValueAtom::Integer(bad_int),
                high: Some(ValueAtom::Integer(bad_int)),
                span: sp,
            }],
            false_value: None,
            span: sp,
        };

        let mut e88_orphan = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(s_a), sp);
        e88_orphan.picture = Some((pic_99, sp));
        let mut e88_u = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(s_a), sp);
        e88_u.usage = Some(UsageKind::Display);
        let mut e88_o = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(s_a), sp);
        e88_o.occurs = Some(occ_min.clone());
        let mut e88_r = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(s_a), sp);
        e88_r.redefines = Some(s_a);

        let mut host = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_b), sp);
        host.picture = Some((pic_99, sp));
        host.occurs = Some(occ_min);
        host.value = Some(ValueClause {
            values: vec![coblang_syntax::ast::ValueRange {
                low: ValueAtom::Integer(bad_int),
                high: None,
                span: sp,
            }],
            false_value: None,
            span: sp,
        });
        host.flags.validation = Some(Box::new(coblang_syntax::ast::DataValidationSpec::default()));

        let e88_filler_err = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Filler, sp);
        let e88_no_val = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(s_a), sp);
        let mut e88_valid = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Filler, sp);
        e88_valid.value = Some(val_1.clone());
        e88_valid.flags.validation = Some(Box::new(coblang_syntax::ast::DataValidationSpec {
            cond88_role: Some(coblang_syntax::ast::Validate88Role::Valid),
            ..coblang_syntax::ast::DataValidationSpec::default()
        }));
        let mut e88_invalid = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Filler, sp);
        e88_invalid.value = Some(val_1);
        e88_invalid.flags.validation = Some(Box::new(coblang_syntax::ast::DataValidationSpec {
            cond88_role: Some(coblang_syntax::ast::Validate88Role::Invalid),
            ..coblang_syntax::ast::DataValidationSpec::default()
        }));

        let data = DataDivision {
            working_storage: vec![
                e88_orphan,
                e88_u,
                e88_o,
                e88_r,
                host,
                e88_filler_err,
                e88_no_val,
                e88_valid,
                e88_invalid,
            ],
            ..DataDivision::default()
        };
        let mut symtab = SymbolTable::default();
        let scope = symtab.create_scope(None);
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = solve_data_division(
            &data,
            scope,
            PictureContext::default(),
            &gnu,
            &mut symtab,
            &mut interner,
            &mut sink,
        );
        assert!(sink.has_errors());
    }

    /// Exercises synthetic AST error guards on `66 RENAMES`, `78` constants, and empty `SAME AS` paths.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn synthetic_renames_and_78_guards() {
        let mut interner = SymbolInterner::new();
        let sp = SourceSpan::new(
            coblang_common::FileId::new(0),
            ByteOffset::ZERO,
            coblang_common::ByteLength::new(1),
            coblang_common::ExpansionId::ROOT,
        );
        let pic_x = lsym(&mut interner, "X");
        let s_a = lsym(&mut interner, "SYN-A");
        let bad_int = lsym(&mut interner, "NOT_AN_INT");
        let occ_min = OccursClause {
            min: 1,
            max: OccursUpperBound::Bounded(2),
            depending_on: None,
            keys: Vec::new(),
            indexed_by: Vec::new(),
            meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
            span: sp,
        };

        let mut e78_p = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Filler, sp);
        e78_p.picture = Some((pic_x, sp));
        let mut e78_o = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(s_a), sp);
        e78_o.occurs = Some(occ_min.clone());
        let mut e78_r = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(s_a), sp);
        e78_r.redefines = Some(s_a);
        let mut e78_empty_v = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(s_a), sp);
        e78_empty_v.value = Some(ValueClause {
            values: Vec::new(),
            false_value: None,
            span: sp,
        });
        let mut e78_unres = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(s_a), sp);
        e78_unres.value = Some(ValueClause {
            values: vec![coblang_syntax::ast::ValueRange {
                low: ValueAtom::Identifier(bad_int),
                high: None,
                span: sp,
            }],
            false_value: None,
            span: sp,
        });

        let mut e66_p = mk_syn_entry(LevelNumber::Renames66, DataEntryName::Filler, sp);
        e66_p.picture = Some((pic_x, sp));
        let mut e66_u = mk_syn_entry(LevelNumber::Renames66, DataEntryName::Named(s_a), sp);
        e66_u.usage = Some(UsageKind::Display);
        let mut e66_o = mk_syn_entry(LevelNumber::Renames66, DataEntryName::Named(s_a), sp);
        e66_o.occurs = Some(occ_min);
        let mut e66_v = mk_syn_entry(LevelNumber::Renames66, DataEntryName::Named(s_a), sp);
        e66_v.value = Some(ValueClause {
            values: Vec::new(),
            false_value: None,
            span: sp,
        });

        let mut same_empty = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_a), sp);
        same_empty.flags.type_role = coblang_syntax::ast::TypeRole::SameAs(Vec::new());

        let data = DataDivision {
            working_storage: vec![
                e78_p,
                e78_o,
                e78_r,
                e78_empty_v,
                e78_unres,
                e66_p,
                e66_u,
                e66_o,
                e66_v,
                same_empty,
            ],
            ..DataDivision::default()
        };
        let mut symtab = SymbolTable::default();
        let scope = symtab.create_scope(None);
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 128);
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = solve_data_division(
            &data,
            scope,
            PictureContext::default(),
            &gnu,
            &mut symtab,
            &mut interner,
            &mut sink,
        );
        assert!(sink.has_errors());
    }

    /// Interns `txt` into `int` without `?` branch overhead for layout unit tests.
    ///
    /// # Arguments
    ///
    /// * `int` - Mutable [`SymbolInterner`].
    /// * `txt` - Symbol text.
    fn lsym(int: &mut SymbolInterner, txt: &str) -> SymbolId {
        int.intern(txt).unwrap_or(SymbolId::new(0))
    }

    /// Wraps `atoms` into a single-atom-per-range [`ValueClause`].
    ///
    /// # Arguments
    ///
    /// * `atoms` - Ordered [`ValueAtom`] list.
    /// * `sp` - Clause [`SourceSpan`].
    fn mk_vc(atoms: Vec<ValueAtom>, sp: SourceSpan) -> ValueClause {
        ValueClause {
            values: atoms
                .into_iter()
                .map(|low| coblang_syntax::ast::ValueRange {
                    low,
                    high: None,
                    span: sp,
                })
                .collect(),
            false_value: None,
            span: sp,
        }
    }

    /// Exercises `ibmcomp`, `TYPEDEF`, `LIKE`, `PICTURE L`, group `USAGE`, `ANY LENGTH`/`NUMERIC`,
    /// preloaded `88` `RENAMES`, `78`/`01 CONSTANT` expressions, and `INDEXED BY` edge branches.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn typedef_like_pic_l_group_usage_and_const_expr_closure() {
        let sp = SourceSpan::new(
            coblang_common::FileId::new(0),
            ByteOffset::new(2),
            coblang_common::ByteLength::new(2),
            coblang_common::ExpansionId::ROOT,
        );
        let mut ibm_c = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = ibm_c.feature_rules.insert(
            coblang_diag::FeatureRuleKey::Ibmcomp,
            FeatureDisposition::Ok,
        );
        assert_eq!(
            SyncDialectRule::from_dialect_config(&ibm_c),
            SyncDialectRule::IbmDefault
        );

        let cob23_td = r"IDENTIFICATION DIVISION.
PROGRAM-ID. TD-U.
DATA DIVISION.
WORKING-STORAGE SECTION.
77 TD-ELEM IS TYPEDEF PIC X(2).
01 TD-INNER IS TYPEDEF.
   05 IN-SYNC PIC S9(4) COMP SYNCHRONIZED.
01 TD-OUTER IS TYPEDEF.
   05 OUT-GRP.
      10 OUT-LEAF PIC X.
   05 OUT-CH TYPE TD-INNER.
01 TD-ALIAS IS TYPEDEF TYPE TD-INNER.
   05 ALIAS-EXTRA PIC X.
01 TD-SELF IS TYPEDEF.
   05 SELF-1 TYPE TD-SELF.
   05 SELF-2 IS TYPEDEF TYPE TD-SELF.
   05 SELF-OK TYPE TD-ELEM.
01 USE-OUTER TYPE TD-OUTER.
77 USE-77-OK TYPE TD-ELEM.
77 USE-77-BAD TYPE TD-INNER.
01 USE-EXT TYPE TD-ELEM IS EXTERNAL IS GLOBAL BASED.
01 DEEP-HOST.
   48 DEEP-INST TYPE TD-INNER.
01 OCC-SYNC-HOST.
   05 ARR-TD TYPE TD-INNER OCCURS 2.
   10 AFTER-ARR PIC X.
01 USE-SELF TYPE TD-SELF.
LOCAL-STORAGE SECTION.
01 LS-TBL.
   05 LS-EL PIC X OCCURS 2 INDEXED BY LS-IDX.
";
        let _ignored = solve_src(cob23_td, &DialectConfig::for_dialect(Dialect::Cobol2023));

        exercise_unit_typedef_and_like_edges(sp);
        exercise_unit_pic_l_and_group_usages(sp);
        exercise_unit_const_exprs_and_preload_edges(sp);
    }

    /// Exercises `TYPEDEF` dialect/clause errors and `LIKE` across levels, `OCCURS`, `GLOBAL`, and `REDEFINES`.
    ///
    /// # Arguments
    ///
    /// * `sp` - Synthetic [`SourceSpan`].
    fn exercise_unit_typedef_and_like_edges(sp: SourceSpan) {
        let mut int = SymbolInterner::new();
        let mut ws = build_unit_typedef_error_entries(sp, &mut int);
        let pic_alpha4 = lsym(&mut int, "X(4)");
        let pic_letters3 = lsym(&mut int, "A(3)");
        let pic_signed92 = lsym(&mut int, "S99");
        append_unit_like_entries(
            &mut ws,
            (pic_alpha4, pic_letters3, pic_signed92),
            sp,
            &mut int,
        );

        let file_glb_sym = lsym(&mut int, "FD-G");
        let base_chr_sym = lsym(&mut int, "BASE-X");
        let fd_r = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
        let mut fd_l = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        fd_l.flags.type_role = coblang_syntax::ast::TypeRole::Like {
            path: vec![base_chr_sym],
            length_delta: 0,
        };
        let mut data = DataDivision {
            working_storage: ws,
            ..DataDivision::default()
        };
        data.file_section.push(coblang_syntax::ast::FdSdEntry {
            kind: coblang_syntax::ast::FdOrSd::Fd,
            file_name: file_glb_sym,
            external: ExternalLinkage::Internal,
            global: GlobalVisibility::Global,
            record_size: None,
            linage: Some(coblang_syntax::ast::LinageSpec {
                body_lines: Vec::new(),
                footing_at: None,
                lines_at_top: None,
                lines_at_bottom: None,
                span: sp,
            }),
            reports: Vec::new(),
            report_spans: Vec::new(),
            label_records_span: None,
            data_records_span: None,
            record_clause_span: None,
            after_fd_span: sp,
            code_set: None,
            syntax_meta: coblang_syntax::ast::FdSyntaxMeta::default(),
            records: vec![fd_r, fd_l],
            span: sp,
        });

        for (base_d, rel_m) in [
            (Dialect::Cobol85, RelaxedSyntaxMode::Strict),
            (Dialect::Cobol85, RelaxedSyntaxMode::Relaxed),
            (Dialect::Cobol2023, RelaxedSyntaxMode::Strict),
        ] {
            let mut dcfg = DialectConfig::for_dialect(base_d);
            dcfg.relaxed_syntax = rel_m;
            dcfg.larger_redefines = FeatureDisposition::Ok;
            let mut st = SymbolTable::default();
            let mut sink = DiagnosticSink::new(WarningPolicy::new(), 300);
            let _ignored = solve_data_division_with_preload(
                SolvedDataLayout::default(),
                &data,
                ScopeId::new(999),
                PictureContext::default(),
                DataLayoutEnv {
                    dialect: &dcfg,
                    symtab: &mut st,
                    interner: &mut int,
                    sink: &mut sink,
                },
            );
            let sc = st.create_scope(None);
            let _ignored = solve_data_division(
                &data,
                sc,
                PictureContext::default(),
                &dcfg,
                &mut st,
                &mut int,
                &mut sink,
            );
        }
    }

    /// Builds synthetic `TYPEDEF` and `TYPE`/`USAGE` clause-error working-storage entries.
    ///
    /// # Arguments
    ///
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `int` - Mutable [`SymbolInterner`].
    fn build_unit_typedef_error_entries(
        sp: SourceSpan,
        int: &mut SymbolInterner,
    ) -> Vec<DataEntry> {
        let sym_typedef = lsym(int, "TD-B");
        let sym_bad_alias = lsym(int, "TD-BAD-AL");
        let sym_missing = lsym(int, "NO-TD");
        let inst_usage_sym = lsym(int, "I-1");
        let inst_type_sym = lsym(int, "I-2");
        let grp_td_sym = lsym(int, "I-3");
        let pic_alpha4 = lsym(int, "X(4)");

        let mut td77 = mk_syn_entry(
            LevelNumber::Independent77,
            DataEntryName::Named(sym_typedef),
            sp,
        );
        td77.flags.type_role = coblang_syntax::ast::TypeRole::Typedef {
            base: None,
            strength: coblang_syntax::ast::TypedefStrength::Weak,
        };
        td77.picture = Some((pic_alpha4, sp));
        let sub77 = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        let mut td5 = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        td5.flags.type_role = coblang_syntax::ast::TypeRole::Typedef {
            base: None,
            strength: coblang_syntax::ast::TypedefStrength::Weak,
        };
        td5.picture = Some((pic_alpha4, sp));
        let mut bad_al = mk_syn_entry(
            LevelNumber::Hierarchy(1),
            DataEntryName::Named(sym_bad_alias),
            sp,
        );
        bad_al.flags.type_role = coblang_syntax::ast::TypeRole::Typedef {
            base: Some((
                sym_missing,
                coblang_syntax::ast::TypeInstanceSyntax::UsageKeyword,
            )),
            strength: coblang_syntax::ast::TypedefStrength::Weak,
        };

        let mut u_inst = mk_syn_entry(
            LevelNumber::Hierarchy(1),
            DataEntryName::Named(inst_usage_sym),
            sp,
        );
        u_inst.flags.type_role = coblang_syntax::ast::TypeRole::TypeInstance {
            type_sym: sym_typedef,
            syntax: coblang_syntax::ast::TypeInstanceSyntax::UsageKeyword,
        };
        u_inst.picture = Some((pic_alpha4, sp));
        let bad_sub = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);

        let mut t_inst = mk_syn_entry(
            LevelNumber::Hierarchy(1),
            DataEntryName::Named(inst_type_sym),
            sp,
        );
        t_inst.flags.type_role = coblang_syntax::ast::TypeRole::TypeInstance {
            type_sym: sym_typedef,
            syntax: coblang_syntax::ast::TypeInstanceSyntax::TypeKeyword,
        };
        t_inst.usage = Some(UsageKind::Display);

        let mut g_td = mk_syn_entry(
            LevelNumber::Hierarchy(1),
            DataEntryName::Named(grp_td_sym),
            sp,
        );
        g_td.flags.type_role = coblang_syntax::ast::TypeRole::Typedef {
            base: None,
            strength: coblang_syntax::ast::TypedefStrength::Weak,
        };
        let mut g_ch = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        g_ch.picture = Some((pic_alpha4, sp));
        let mut top48 = mk_syn_entry(LevelNumber::Hierarchy(48), DataEntryName::Filler, sp);
        top48.flags.type_role = coblang_syntax::ast::TypeRole::TypeInstance {
            type_sym: grp_td_sym,
            syntax: coblang_syntax::ast::TypeInstanceSyntax::UsageKeyword,
        };
        vec![
            td77, sub77, td5, bad_al, u_inst, bad_sub, t_inst, g_td, g_ch, top48,
        ]
    }

    /// Appends `LIKE` entries covering `01`, `77`, `05`, `OCCURS` parent, `GLOBAL`, `REDEFINES`, and value-fit edges.
    ///
    /// # Arguments
    ///
    /// * `ws` - Working-storage entry vector.
    /// * `pics` - `(pic_alpha4, pic_letters3, pic_signed92)` picture symbols.
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `int` - Mutable [`SymbolInterner`].
    fn append_unit_like_entries(
        ws: &mut Vec<DataEntry>,
        pics: (SymbolId, SymbolId, SymbolId),
        sp: SourceSpan,
        int: &mut SymbolInterner,
    ) {
        let (pic_alpha4, pic_letters3, pic_signed92) = pics;
        let sym_grp = lsym(int, "BASE-G");
        let sym_chr = lsym(int, "BASE-X");
        let sym_let = lsym(int, "BASE-A");
        let sym_num = lsym(int, "BASE-9");
        let sym_ptr = lsym(int, "BASE-P");
        let sym_c88 = lsym(int, "C-88");

        let mut grp_e = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(sym_grp), sp);
        grp_e.flags.global = GlobalVisibility::Global;
        let mut chr_e = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Named(sym_chr), sp);
        chr_e.picture = Some((pic_alpha4, sp));
        let mut c88_e = mk_syn_entry(LevelNumber::Condition88, DataEntryName::Named(sym_c88), sp);
        c88_e.value = Some(mk_vc(
            vec![ValueAtom::Figurative(FigurativeValue::Space)],
            sp,
        ));
        let mut let_e = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Named(sym_let), sp);
        let_e.picture = Some((pic_letters3, sp));
        let mut num_e = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Named(sym_num), sp);
        num_e.picture = Some((pic_signed92, sp));
        num_e.value = Some(mk_vc(vec![ValueAtom::Integer(lsym(int, "+5"))], sp));
        let mut fit_zero = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        fit_zero.picture = Some((lsym(int, "9"), sp));
        fit_zero.value = Some(mk_vc(vec![ValueAtom::Integer(lsym(int, "05"))], sp));
        let mut fit_nondig = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        fit_nondig.picture = Some((lsym(int, "99"), sp));
        fit_nondig.value = Some(mk_vc(
            vec![ValueAtom::Decimal {
                digits: lsym(int, "1A"),
                scale: ScaleFactor::ZERO,
                sign: coblang_syntax::LiteralSign::Unsigned,
            }],
            sp,
        ));
        let mut ptr_e = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Named(sym_ptr), sp);
        ptr_e.usage = Some(UsageKind::Pointer);
        ws.extend([
            grp_e, chr_e, c88_e, let_e, num_e, fit_zero, fit_nondig, ptr_e,
        ]);
        append_unit_like_instances(
            ws,
            (sym_grp, sym_chr, sym_let, sym_num, sym_ptr, sym_c88),
            pic_alpha4,
            sp,
            int,
        );
    }

    /// Appends `TypeRole::Like` instance entries onto `ws`.
    ///
    /// # Arguments
    ///
    /// * `ws` - Working-storage entry vector.
    /// * `targets` - `(sym_grp, sym_chr, sym_let, sym_num, sym_ptr, sym_c88)` target symbols.
    /// * `pic_alpha4` - `"X(4)"` picture symbol.
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `int` - Mutable [`SymbolInterner`].
    fn append_unit_like_instances(
        ws: &mut Vec<DataEntry>,
        targets: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
        pic_alpha4: SymbolId,
        sp: SourceSpan,
        int: &mut SymbolInterner,
    ) {
        let (sym_grp, sym_chr, sym_let, sym_num, sym_ptr, sym_c88) = targets;
        let mk_like = |lvl: LevelNumber, nm: DataEntryName, path: Vec<SymbolId>, delta: i32| {
            let mut e = mk_syn_entry(lvl, nm, sp);
            e.flags.type_role = coblang_syntax::ast::TypeRole::Like {
                path,
                length_delta: delta,
            };
            e
        };
        let mut occ_host = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
        occ_host.occurs = Some(OccursClause {
            min: 2,
            max: OccursUpperBound::Bounded(2),
            depending_on: None,
            keys: Vec::new(),
            indexed_by: Vec::new(),
            meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
            span: sp,
        });
        let sub_g = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        let mut sub_l = mk_syn_entry(LevelNumber::Hierarchy(10), DataEntryName::Filler, sp);
        sub_l.picture = Some((pic_alpha4, sp));
        let s_l5 = lsym(int, "L5-B");
        let mut l5_base = mk_like(
            LevelNumber::Hierarchy(5),
            DataEntryName::Named(s_l5),
            vec![sym_let],
            1,
        );
        l5_base.flags.global = GlobalVisibility::Global;
        let mut l5_smaller = mk_like(
            LevelNumber::Hierarchy(5),
            DataEntryName::Filler,
            vec![sym_let],
            -1,
        );
        l5_smaller.redefines = Some(s_l5);
        let mut l5_larger = mk_like(
            LevelNumber::Hierarchy(5),
            DataEntryName::Filler,
            vec![sym_num],
            4,
        );
        l5_larger.redefines = Some(s_l5);
        ws.extend([
            mk_like(
                LevelNumber::Hierarchy(1),
                DataEntryName::Named(lsym(int, "L01")),
                vec![sym_grp],
                2,
            ),
            mk_like(
                LevelNumber::Independent77,
                DataEntryName::Named(lsym(int, "L77")),
                vec![sym_chr],
                -1,
            ),
            mk_like(
                LevelNumber::Independent77,
                DataEntryName::Filler,
                Vec::new(),
                0,
            ),
            mk_like(
                LevelNumber::Hierarchy(1),
                DataEntryName::Filler,
                vec![sym_c88],
                0,
            ),
            occ_host,
            sub_g,
            sub_l,
            l5_base,
            l5_smaller,
            l5_larger,
            mk_like(
                LevelNumber::Hierarchy(5),
                DataEntryName::Filler,
                vec![sym_ptr],
                0,
            ),
        ]);
    }

    /// Exercises `PICTURE L`, `canonical_group_usage_label`, `validate_group_usage_compatibility`,
    /// `ANY LENGTH`/`DYNAMIC LENGTH`/`ANY NUMERIC`, float ODO, `INDEXED BY`, and `PIC (K-STR)`.
    ///
    /// # Arguments
    ///
    /// * `sp` - Synthetic [`SourceSpan`].
    fn exercise_unit_pic_l_and_group_usages(sp: SourceSpan) {
        let mut int = SymbolInterner::new();
        let s_num = lsym(&mut int, "LEN-N");
        let s_txt = lsym(&mut int, "LEN-T");
        let s_undef = lsym(&mut int, "NO-L");
        let pic_num4 = lsym(&mut int, "9(4)");
        let pic_chr1 = lsym(&mut int, "X");
        let pic_chr4 = lsym(&mut int, "X(4)");
        let pic_dig1 = lsym(&mut int, "9");
        let pic_dig2 = lsym(&mut int, "99");
        let pic_frac = lsym(&mut int, "V9");
        let p_lx = lsym(&mut int, "LX(4)");
        let p_lx_lo = lsym(&mut int, "lx(4)");

        let mut ws = Vec::new();
        let mut n_it = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Named(s_num), sp);
        n_it.picture = Some((pic_num4, sp));
        let mut t_it = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Named(s_txt), sp);
        t_it.picture = Some((pic_chr4, sp));

        let mut dep_no_l = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
        dep_no_l.picture = Some((lsym(&mut int, "X(L)"), sp));
        dep_no_l.flags.pic_depending_on = Some((vec![s_num], sp));

        let mut dep_occ = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
        dep_occ.picture = Some((pic_chr4, sp));
        dep_occ.flags.pic_depending_on = Some((vec![s_num], sp));
        dep_occ.occurs = Some(OccursClause {
            min: 1,
            max: OccursUpperBound::Bounded(2),
            depending_on: None,
            keys: Vec::new(),
            indexed_by: Vec::new(),
            meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
            span: sp,
        });

        let mut l_bad_nm = mk_syn_entry(
            LevelNumber::Independent77,
            DataEntryName::Named(lsym(&mut int, "BAD-L")),
            sp,
        );
        l_bad_nm.picture = Some((p_lx_lo, sp));
        l_bad_nm.value = Some(mk_vc(
            vec![ValueAtom::Figurative(FigurativeValue::Space)],
            sp,
        ));
        l_bad_nm.blank_when_zero = BlankWhenZeroMode::BlankWhenZero;
        l_bad_nm.justified = JustificationMode::JustifiedRight;
        let mut l_bad_fl = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
        l_bad_fl.picture = Some((p_lx, sp));

        ws.extend([n_it, t_it, dep_no_l, dep_occ, l_bad_nm, l_bad_fl]);
        for (p_raw, u_opt) in [
            ("L9(2)", None),
            ("XL", None),
            ("LLX", None),
            ("LX(4)", Some(UsageKind::Binary)),
        ] {
            let mut e = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
            e.picture = Some((lsym(&mut int, p_raw), sp));
            e.usage = u_opt;
            e.flags.pic_depending_on = Some((vec![s_num], sp));
            ws.push(e);
        }
        for path in [vec![s_num], vec![s_txt], vec![s_undef], Vec::new()] {
            let mut e = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
            e.picture = Some((p_lx, sp));
            e.usage = Some(UsageKind::Display);
            e.flags.pic_depending_on = Some((path, sp));
            ws.push(e);
        }

        append_unit_group_usages_and_misc(
            &mut ws,
            (pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac),
            sp,
            &mut int,
        );

        let data = DataDivision {
            working_storage: ws,
            ..DataDivision::default()
        };
        let mut dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
        dcfg.default_byte = Some(0xFF);
        for cur_ch in ['$', 'L'] {
            let mut st = SymbolTable::default();
            let sc = st.create_scope(None);
            let mut sink = DiagnosticSink::new(WarningPolicy::new(), 500);
            let pctx = PictureContext {
                currency_symbol: cur_ch,
                ..PictureContext::default()
            };
            let _ignored =
                solve_data_division(&data, sc, pctx, &dcfg, &mut st, &mut int, &mut sink);
        }
    }

    /// Appends group `USAGE` combinations, `CRT STATUS`, `ANY LENGTH`/`NUMERIC`, float ODO, and `PIC (K-STR)`.
    ///
    /// # Arguments
    ///
    /// * `ws` - Working-storage entry vector.
    /// * `pics` - `(pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac)` symbols.
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `int` - Mutable [`SymbolInterner`].
    fn append_unit_group_usages_and_misc(
        ws: &mut Vec<DataEntry>,
        pics: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
        sp: SourceSpan,
        int: &mut SymbolInterner,
    ) {
        let (pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac) = pics;
        for u in [
            UsageKind::Display,
            UsageKind::Display1,
            UsageKind::Binary,
            UsageKind::Comp5,
            UsageKind::PackedDecimal,
            UsageKind::Comp6,
            UsageKind::CompX,
            UsageKind::CompN,
            UsageKind::FloatShort,
            UsageKind::FloatLong,
            UsageKind::FloatExtended,
            UsageKind::FloatDecimal16,
            UsageKind::FloatDecimal34,
            UsageKind::Pointer,
            UsageKind::ProgramPointer,
            UsageKind::FunctionPointer,
            UsageKind::Index,
            UsageKind::National,
            UsageKind::Utf8,
            UsageKind::Bit,
            UsageKind::ObjectReference(None),
            UsageKind::BinaryCharSigned,
            UsageKind::BinaryShortSigned,
            UsageKind::BinaryLongSigned,
            UsageKind::BinaryDoubleSigned,
            UsageKind::BinaryCLongSigned,
        ] {
            let mut g = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
            g.usage = Some(u.clone());
            let mut c_ok = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
            c_ok.usage = Some(u.clone());
            c_ok.picture = Some((pic_chr1, sp));
            let mut c_bad = mk_syn_entry(
                LevelNumber::Hierarchy(5),
                DataEntryName::Named(lsym(int, "CU")),
                sp,
            );
            c_bad.usage = Some(if u == UsageKind::Display {
                UsageKind::Comp5
            } else {
                UsageKind::Display
            });
            c_bad.picture = Some((pic_dig1, sp));
            ws.extend([g, c_ok, c_bad]);
        }
        append_unit_any_len_odo_and_pic_const(
            ws,
            (pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac),
            sp,
            int,
        );
    }

    /// Appends pointer-group children, `CRT STATUS`, `ANY LENGTH`/`NUMERIC`, float ODO, and `PIC (K-STR)`.
    ///
    /// # Arguments
    ///
    /// * `ws` - Working-storage entry vector.
    /// * `pics` - `(pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac)` symbols.
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `int` - Mutable [`SymbolInterner`].
    fn append_unit_any_len_odo_and_pic_const(
        ws: &mut Vec<DataEntry>,
        pics: (SymbolId, SymbolId, SymbolId, SymbolId, SymbolId),
        sp: SourceSpan,
        int: &mut SymbolInterner,
    ) {
        let (pic_chr1, pic_chr4, pic_dig1, pic_dig2, pic_frac) = pics;
        let mut pg = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
        pg.usage = Some(UsageKind::Pointer);
        let mut pc1 = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        pc1.picture = Some((pic_chr4, sp));
        let mut pc2 = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        pc2.picture = Some((pic_dig2, sp));
        let mut crt = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
        crt.picture = Some((pic_chr4, sp));
        crt.flags.special_names_role = Some(coblang_syntax::ast::SpecialNamesDataRole::CrtStatus);
        ws.extend([pg, pc1, pc2, crt]);

        for (mode, pic) in [
            (
                coblang_syntax::ast::LengthVariability::DynamicLength,
                pic_chr1,
            ),
            (coblang_syntax::ast::LengthVariability::AnyLength, pic_chr1),
            (coblang_syntax::ast::LengthVariability::AnyLength, pic_chr4),
            (coblang_syntax::ast::LengthVariability::AnyLength, pic_dig1),
            (coblang_syntax::ast::LengthVariability::AnyNumeric, pic_dig1),
            (coblang_syntax::ast::LengthVariability::AnyNumeric, pic_dig2),
            (coblang_syntax::ast::LengthVariability::AnyNumeric, pic_frac),
        ] {
            let mut e = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
            e.picture = Some((pic, sp));
            e.flags.length_mode = mode;
            ws.push(e);
        }
        let mut snk = DiagnosticSink::new(WarningPolicy::new(), 10);
        validate_any_numeric_picture(
            sp,
            &HirType::Pointer,
            Some(lsym(int, "AN-N")),
            int,
            &mut snk,
        );

        let s_flt = lsym(int, "ODO-FLT");
        let mut flt_i = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_flt), sp);
        flt_i.usage = Some(UsageKind::FloatShort);
        let odo_h = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Filler, sp);
        let mut odo_c = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        odo_c.picture = Some((pic_chr1, sp));
        odo_c.occurs = Some(OccursClause {
            min: 1,
            max: OccursUpperBound::Bounded(3),
            depending_on: Some(vec![s_flt]),
            keys: Vec::new(),
            indexed_by: vec![lsym(int, "IDX-N")],
            meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
            span: sp,
        });
        let s_var = lsym(int, "PVAR");
        let mut pv = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Named(s_var), sp);
        pv.picture = Some((pic_chr1, sp));
        let s_ks = lsym(int, "K-STR-P");
        let mut ks = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(s_ks), sp);
        ks.value = Some(mk_vc(
            vec![ValueAtom::String {
                bytes: b"HI".to_vec(),
                prefix: coblang_syntax::StringPrefix::Plain,
            }],
            sp,
        ));
        let mut u_pv = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
        u_pv.picture = Some((lsym(int, "X(PVAR)"), sp));
        let mut u_ks = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Filler, sp);
        u_ks.picture = Some((lsym(int, "X(K-STR-P)"), sp));
        ws.extend([flt_i, odo_h, odo_c, pv, ks, u_pv, u_ks]);
    }

    /// Exercises `78`/`01 CONSTANT` expressions (`NEXT`, `START OF`, `FROM`, `LENGTH OF`, precedence, `&`)
    /// and preloaded `88` `RENAMES`.
    ///
    /// # Arguments
    ///
    /// * `sp` - Synthetic [`SourceSpan`].
    fn exercise_unit_const_exprs_and_preload_edges(sp: SourceSpan) {
        let mut int = SymbolInterner::new();
        let s_ghost = lsym(&mut int, "GHOST-IT");
        let s_pre88 = lsym(&mut int, "PRE-88");
        let data = build_unit_const_data_division(&mut int, s_ghost, s_pre88, sp);

        let mut ibm_s = DialectConfig::for_dialect(Dialect::Ibm);
        ibm_s.relaxed_syntax = RelaxedSyntaxMode::Strict;
        let mut ibm_r = DialectConfig::for_dialect(Dialect::Ibm);
        ibm_r.relaxed_syntax = RelaxedSyntaxMode::Relaxed;
        let mut r_err = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = r_err.feature_rules.insert(
            coblang_diag::FeatureRuleKey::LengthInDataDivision,
            FeatureDisposition::Error,
        );
        let mut r_ok = DialectConfig::for_dialect(Dialect::Ibm);
        let _ignored = r_ok.feature_rules.insert(
            coblang_diag::FeatureRuleKey::LengthInDataDivision,
            FeatureDisposition::Ok,
        );

        for dcfg in [
            DialectConfig::for_dialect(Dialect::Gnu),
            ibm_s,
            ibm_r,
            r_err,
            r_ok,
        ] {
            let mut st = SymbolTable::default();
            let sc = st.create_scope(None);
            st.insert_symbol(
                sc,
                s_ghost,
                SymbolCandidate {
                    target: ResolvedSymbol::DataItem(DataItemId::new(999_999)),
                    qualifiers: Vec::new(),
                    visibility: GlobalVisibility::Local,
                },
            );
            st.insert_symbol(
                sc,
                s_pre88,
                SymbolCandidate {
                    target: ResolvedSymbol::DataItem(DataItemId::new(0)),
                    qualifiers: Vec::new(),
                    visibility: GlobalVisibility::Local,
                },
            );
            let mut preload = SolvedDataLayout::default();
            preload.items.push(HirDataItem {
                id: DataItemId::new(0),
                scope: sc,
                name: Some(s_pre88),
                level: LevelNumber::Condition88,
                parent: None,
                children: Vec::new(),
                section: HirStorageSection::WorkingStorage,
                ty: HirType::Alphanumeric {
                    byte_len: 1,
                    justified: coblang_hir::JustifiedSpec::Left,
                },
                byte_offset: ByteOffset::ZERO,
                total_byte_size: 1,
                dimensions: Vec::new(),
                redefines: None,
                strong_typedef: None,
                initial_value: None,
                span: sp,
            });
            let mut sink = DiagnosticSink::new(WarningPolicy::new(), 500);
            let _ignored = solve_data_division_with_preload(
                preload,
                &data,
                sc,
                PictureContext::default(),
                DataLayoutEnv {
                    dialect: &dcfg,
                    symtab: &mut st,
                    interner: &mut int,
                    sink: &mut sink,
                },
            );
        }
    }

    /// Builds a [`DataDivision`] exercising all constant-expression evaluators and `RENAMES` on `s_pre88`.
    ///
    /// # Arguments
    ///
    /// * `int` - Mutable [`SymbolInterner`].
    /// * `s_ghost` - Pre-bound out-of-bounds [`DataItemId`] symbol.
    /// * `s_pre88` - Pre-bound level-`88` [`DataItemId`] symbol.
    /// * `sp` - Synthetic [`SourceSpan`].
    fn build_unit_const_data_division(
        int: &mut SymbolInterner,
        s_ghost: SymbolId,
        s_pre88: SymbolId,
        sp: SourceSpan,
    ) -> DataDivision {
        let kw_next = lsym(int, "NEXT");
        let kw_start = lsym(int, "START");
        let kw_from = lsym(int, "FROM");
        let kw_len = lsym(int, "LENGTH");
        let op_add = lsym(int, "+");
        let op_sub = lsym(int, "-");
        let op_mul = lsym(int, "*");
        let op_div = lsym(int, "/");
        let op_amp = lsym(int, "&");
        let lp = lsym(int, "(");
        let rp = lsym(int, ")");
        let pic_chr4 = lsym(int, "X(4)");
        let pic_dig2 = lsym(int, "99");
        let s_ws_x = lsym(int, "WS-X");

        let mk_c78 = |nm: SymbolId, atoms: Vec<ValueAtom>| {
            let mut e = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(nm), sp);
            e.value = Some(mk_vc(atoms, sp));
            e
        };
        let mut ren = mk_syn_entry(
            LevelNumber::Renames66,
            DataEntryName::Named(lsym(int, "R88")),
            sp,
        );
        ren.renames = Some(coblang_syntax::ast::RenamesRange {
            from: vec![s_pre88],
            thru: None,
            span: sp,
        });
        let mut ws_x = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_ws_x), sp);
        ws_x.picture = Some((pic_chr4, sp));

        let mut ws = vec![
            ren,
            mk_c78(lsym(int, "KN0"), vec![ValueAtom::Identifier(kw_next)]),
            ws_x,
            mk_c78(lsym(int, "KN1"), vec![ValueAtom::Identifier(kw_next)]),
            mk_c78(
                lsym(int, "KS1"),
                vec![
                    ValueAtom::Identifier(kw_start),
                    ValueAtom::Identifier(s_ws_x),
                ],
            ),
            mk_c78(
                lsym(int, "KS2"),
                vec![
                    ValueAtom::Identifier(kw_start),
                    ValueAtom::Identifier(lsym(int, "NO-IT")),
                ],
            ),
        ];
        append_unit_const_length_and_arith(
            &mut ws,
            (
                kw_from, kw_start, kw_len, op_add, op_sub, op_mul, op_div, op_amp, lp, rp,
            ),
            (pic_chr4, pic_dig2, s_ghost, s_ws_x),
            sp,
            int,
        );

        let s_lk = lsym(int, "LK-A");
        let s_1 = lsym(int, "1");
        let mut lk_a = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_lk), sp);
        lk_a.picture = Some((pic_chr4, sp));
        let linkage = vec![
            lk_a,
            mk_c78(lsym(int, "LKN"), vec![ValueAtom::Identifier(kw_next)]),
            mk_c78(
                lsym(int, "LKS"),
                vec![ValueAtom::Identifier(kw_start), ValueAtom::Identifier(s_lk)],
            ),
            mk_c78(
                lsym(int, "LKNS"),
                vec![
                    ValueAtom::Identifier(kw_next),
                    ValueAtom::Identifier(op_add),
                    ValueAtom::Identifier(kw_start),
                    ValueAtom::Identifier(s_lk),
                    ValueAtom::Identifier(op_add),
                    ValueAtom::Integer(s_1),
                ],
            ),
        ];
        DataDivision {
            working_storage: ws,
            linkage,
            ..DataDivision::default()
        }
    }

    /// Appends `LENGTH OF`, arithmetic precedence, string `&`, and invalid constant expressions onto `ws`.
    ///
    /// # Arguments
    ///
    /// * `ws` - Working-storage entry vector.
    /// * `ops` - Keyword and operator symbols.
    /// * `refs` - `(pic_chr4, pic_dig2, s_ghost, s_ws_x)` symbols.
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `int` - Mutable [`SymbolInterner`].
    fn append_unit_const_length_and_arith(
        ws: &mut Vec<DataEntry>,
        ops: (
            SymbolId,
            SymbolId,
            SymbolId,
            SymbolId,
            SymbolId,
            SymbolId,
            SymbolId,
            SymbolId,
            SymbolId,
            SymbolId,
        ),
        refs: (SymbolId, SymbolId, SymbolId, SymbolId),
        sp: SourceSpan,
        int: &mut SymbolInterner,
    ) {
        let (kw_from, kw_start, kw_len, op_add, op_sub, op_mul, op_div, op_amp, lp, rp) = ops;
        let (pic_chr4, pic_dig2, s_ghost, s_ws_x) = refs;
        let sym_one = lsym(int, "1");
        let s_cnt = lsym(int, "CNT-C");
        let mut cnt = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_cnt), sp);
        cnt.picture = Some((pic_dig2, sp));

        let mk_len = |nm: SymbolId, tgt: SymbolId| {
            let mut e = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(nm), sp);
            e.value = Some(mk_vc(
                vec![
                    ValueAtom::Identifier(kw_len),
                    ValueAtom::Identifier(tgt),
                    ValueAtom::Identifier(op_add),
                    ValueAtom::Integer(sym_one),
                ],
                sp,
            ));
            e
        };

        let stat_grp = lsym(int, "OPEN-S");
        let os = mk_syn_entry(
            LevelNumber::Hierarchy(1),
            DataEntryName::Named(stat_grp),
            sp,
        );
        let mut so = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        so.occurs = Some(OccursClause {
            min: 2,
            max: OccursUpperBound::Bounded(2),
            depending_on: None,
            keys: Vec::new(),
            indexed_by: Vec::new(),
            meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
            span: sp,
        });
        let mut sl = mk_syn_entry(LevelNumber::Hierarchy(10), DataEntryName::Filler, sp);
        sl.picture = Some((pic_chr4, sp));
        let k_open_stat = mk_len(lsym(int, "KOS"), stat_grp);

        let odo_grp = lsym(int, "OPEN-O");
        let oo = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(odo_grp), sp);
        let mut su = mk_syn_entry(LevelNumber::Hierarchy(5), DataEntryName::Filler, sp);
        su.occurs = Some(OccursClause {
            min: 1,
            max: OccursUpperBound::Unbounded,
            depending_on: Some(vec![s_cnt]),
            keys: Vec::new(),
            indexed_by: Vec::new(),
            meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
            span: sp,
        });
        let mut go = mk_syn_entry(LevelNumber::Hierarchy(10), DataEntryName::Filler, sp);
        go.picture = Some((pic_chr4, sp));
        go.occurs = Some(OccursClause {
            min: 1,
            max: OccursUpperBound::Bounded(3),
            depending_on: Some(vec![s_cnt]),
            keys: Vec::new(),
            indexed_by: Vec::new(),
            meta: coblang_syntax::ast::OccursSyntaxMeta::default(),
            span: sp,
        });
        let k_open_odo = mk_len(lsym(int, "KOO"), odo_grp);

        let s_dyn = lsym(int, "DYN-I");
        let mut dyn_i = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(s_dyn), sp);
        dyn_i.picture = Some((pic_chr4, sp));
        dyn_i.flags.length_mode = coblang_syntax::ast::LengthVariability::DynamicLength;
        ws.extend([cnt, os, so, sl, k_open_stat, oo, su, go, k_open_odo, dyn_i]);
        let no_tgt = lsym(int, "NO-T");
        let bl_ptr = lsym(int, "POINTER");
        let bl_lng = lsym(int, "BINARY-LONG");
        let bl_sht = lsym(int, "BINARY-SHORT");
        let bl_chr = lsym(int, "BINARY-CHAR");
        for (knm, tgt) in [
            ("KCO", odo_grp),
            ("KDY", s_dyn),
            ("KCS", s_ws_x),
            ("KGH", s_ghost),
            ("KUN", no_tgt),
            ("KBG", SymbolId::new(777_123)),
            ("KBP", bl_ptr),
            ("KBL", bl_lng),
            ("KBS", bl_sht),
            ("KBC", bl_chr),
        ] {
            ws.push(mk_len(lsym(int, knm), tgt));
        }
        append_unit_const_arith_and_concat(
            ws,
            [
                kw_from, kw_start, kw_len, op_add, op_sub, op_mul, op_div, op_amp, lp, rp,
            ],
            s_ws_x,
            sp,
            int,
        );
    }

    /// Appends `78` left-to-right, `01 CONSTANT` precedence, `&` concatenation, and invalid constant expressions.
    ///
    /// # Arguments
    ///
    /// * `ws` - Working-storage entry vector.
    /// * `ops` - Keyword and operator symbol array.
    /// * `s_ws_x` - Non-constant working-storage item symbol.
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `int` - Mutable [`SymbolInterner`].
    fn append_unit_const_arith_and_concat(
        ws: &mut Vec<DataEntry>,
        ops: [SymbolId; 10],
        s_ws_x: SymbolId,
        sp: SourceSpan,
        int: &mut SymbolInterner,
    ) {
        let [
            kw_from,
            kw_start,
            kw_len,
            op_add,
            op_sub,
            op_mul,
            op_div,
            op_amp,
            lp,
            rp,
        ] = ops;
        let sym_two = lsym(int, "2");
        let sym_ten = lsym(int, "10");
        let sym_zero = lsym(int, "0");
        let cst_pos = lsym(int, "KP");
        let cst_neg = lsym(int, "KN");
        let cst_str = lsym(int, "KSTR");
        let sc5 = ScaleFactor::try_new(5).unwrap_or(ScaleFactor::ZERO);
        let sc1 = ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO);
        for (nm, atoms) in [
            (cst_pos, vec![ValueAtom::Integer(sym_ten)]),
            (
                cst_neg,
                vec![ValueAtom::Identifier(op_sub), ValueAtom::Integer(sym_two)],
            ),
            (
                lsym(int, "KFR"),
                vec![
                    ValueAtom::Identifier(kw_from),
                    ValueAtom::Identifier(cst_pos),
                ],
            ),
            (
                lsym(int, "K2I"),
                vec![
                    ValueAtom::Identifier(lsym(int, "OKW")),
                    ValueAtom::Identifier(cst_pos),
                ],
            ),
            (
                lsym(int, "K2N"),
                vec![ValueAtom::Integer(sym_ten), ValueAtom::Integer(sym_two)],
            ),
            (
                lsym(int, "K-EMPTY-TXT"),
                vec![ValueAtom::Integer(lsym(int, ""))],
            ),
            (
                lsym(int, "K-PLUS-TXT"),
                vec![ValueAtom::Integer(lsym(int, "+"))],
            ),
            (
                cst_str,
                vec![ValueAtom::String {
                    bytes: b"AB".to_vec(),
                    prefix: coblang_syntax::StringPrefix::Plain,
                }],
            ),
        ] {
            let mut e = mk_syn_entry(LevelNumber::Constant78, DataEntryName::Named(nm), sp);
            e.value = Some(mk_vc(atoms, sp));
            ws.push(e);
        }
        append_unit_ltr_c78_entry(
            ws,
            [
                op_add, op_sub, op_mul, op_div, rp, cst_pos, cst_neg, sym_zero,
            ],
            (sc5, sc1),
            sp,
            int,
        );
        append_unit_c01_and_concat_entries(
            ws,
            [op_add, op_sub, op_mul, op_div, op_amp, lp, rp],
            [sym_two, sym_ten, sym_zero, cst_str],
            sp,
            int,
        );
        append_unit_malformed_c78_entries(ws, [kw_start, kw_len, op_add, sym_two, s_ws_x], sp, int);
    }

    /// Appends the left-to-right `78 KLTR` constant expression onto `ws`.
    ///
    /// # Arguments
    ///
    /// * `ws` - Working-storage entry vector.
    /// * `syms` - `[op_add, op_sub, op_mul, op_div, rp, cst_pos, cst_neg, sym_zero]` symbols.
    /// * `scales` - `(sc5, sc1)` scale factors.
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `int` - Mutable [`SymbolInterner`].
    fn append_unit_ltr_c78_entry(
        ws: &mut Vec<DataEntry>,
        syms: [SymbolId; 8],
        scales: (ScaleFactor, ScaleFactor),
        sp: SourceSpan,
        int: &mut SymbolInterner,
    ) {
        let [
            op_add,
            op_sub,
            op_mul,
            op_div,
            rp,
            cst_pos,
            cst_neg,
            sym_zero,
        ] = syms;
        let (sc5, sc1) = scales;
        let s_125 = lsym(int, "125");
        let mut e = mk_syn_entry(
            LevelNumber::Constant78,
            DataEntryName::Named(lsym(int, "KLTR")),
            sp,
        );
        e.value = Some(mk_vc(
            vec![
                ValueAtom::Integer(lsym(int, ".5")),
                ValueAtom::Identifier(op_add),
                ValueAtom::Float(lsym(int, "+.5")),
                ValueAtom::Identifier(op_sub),
                ValueAtom::Integer(lsym(int, "-.5")),
                ValueAtom::Identifier(op_add),
                ValueAtom::Integer(lsym(int, "12,3")),
                ValueAtom::Identifier(op_add),
                ValueAtom::Decimal {
                    digits: s_125,
                    scale: sc5,
                    sign: coblang_syntax::LiteralSign::Positive,
                },
                ValueAtom::Identifier(op_add),
                ValueAtom::Decimal {
                    digits: s_125,
                    scale: sc1,
                    sign: coblang_syntax::LiteralSign::Negative,
                },
                ValueAtom::Identifier(op_mul),
                ValueAtom::Identifier(cst_pos),
                ValueAtom::Identifier(op_div),
                ValueAtom::Identifier(cst_neg),
                ValueAtom::Identifier(op_div),
                ValueAtom::Integer(sym_zero),
                ValueAtom::Identifier(rp),
            ],
            sp,
        ));
        ws.push(e);
    }

    /// Appends `01 CONSTANT` precedence and `&` concatenation entries onto `ws`.
    ///
    /// # Arguments
    ///
    /// * `ws` - Working-storage entry vector.
    /// * `ops` - `[op_add, op_sub, op_mul, op_div, op_amp, lp, rp]` symbols.
    /// * `vals` - `[sym_two, sym_ten, sym_zero, cst_str]` symbols.
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `int` - Mutable [`SymbolInterner`].
    fn append_unit_c01_and_concat_entries(
        ws: &mut Vec<DataEntry>,
        ops: [SymbolId; 7],
        vals: [SymbolId; 4],
        sp: SourceSpan,
        int: &mut SymbolInterner,
    ) {
        let [op_add, op_sub, op_mul, op_div, op_amp, lp, rp] = ops;
        let [sym_two, sym_ten, sym_zero, cst_str] = vals;
        let push_c01 = |out: &mut Vec<DataEntry>, nm: SymbolId, atoms: Vec<ValueAtom>| {
            let mut e = mk_syn_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(nm), sp);
            e.flags.residency = ResidencyKind::CompileTimeConstant;
            e.value = Some(mk_vc(atoms, sp));
            out.push(e);
        };
        push_c01(
            ws,
            lsym(int, "CPREC"),
            vec![
                ValueAtom::Identifier(op_add),
                ValueAtom::Integer(sym_two),
                ValueAtom::Identifier(op_sub),
                ValueAtom::Identifier(lp),
                ValueAtom::Identifier(op_sub),
                ValueAtom::Integer(sym_two),
                ValueAtom::Identifier(rp),
                ValueAtom::Identifier(op_mul),
                ValueAtom::Integer(sym_two),
                ValueAtom::Identifier(op_div),
                ValueAtom::Integer(sym_two),
                ValueAtom::Identifier(op_div),
                ValueAtom::Integer(sym_zero),
                ValueAtom::Identifier(op_sub),
                ValueAtom::Integer(sym_ten),
                ValueAtom::Identifier(rp),
            ],
        );
        for (nm, atoms) in [
            (
                "CUNC",
                vec![ValueAtom::Identifier(lp), ValueAtom::Integer(sym_two)],
            ),
            (
                "CBAD",
                vec![ValueAtom::Identifier(rp), ValueAtom::Integer(sym_two)],
            ),
            (
                "CCAT1",
                vec![
                    ValueAtom::Identifier(cst_str),
                    ValueAtom::Identifier(op_amp),
                    ValueAtom::Identifier(op_sub),
                    ValueAtom::String {
                        bytes: b"CD".to_vec(),
                        prefix: coblang_syntax::StringPrefix::Plain,
                    },
                ],
            ),
            (
                "CCAT2",
                vec![
                    ValueAtom::Identifier(cst_str),
                    ValueAtom::Identifier(op_amp),
                    ValueAtom::Integer(sym_two),
                ],
            ),
        ] {
            push_c01(ws, lsym(int, nm), atoms);
        }
    }

    /// Appends malformed `78` constant-expression entries onto `ws`.
    ///
    /// # Arguments
    ///
    /// * `ws` - Working-storage entry vector.
    /// * `syms` - `[kw_start, kw_len, op_add, sym_two, s_ws_x]` symbols.
    /// * `sp` - Synthetic [`SourceSpan`].
    /// * `int` - Mutable [`SymbolInterner`].
    fn append_unit_malformed_c78_entries(
        ws: &mut Vec<DataEntry>,
        syms: [SymbolId; 5],
        sp: SourceSpan,
        int: &mut SymbolInterner,
    ) {
        let [kw_start, kw_len, op_add, sym_two, s_ws_x] = syms;
        for (nm, atoms) in [
            (
                "KSBAD",
                vec![ValueAtom::Identifier(kw_start), ValueAtom::Integer(sym_two)],
            ),
            (
                "KLBAD",
                vec![ValueAtom::Identifier(kw_len), ValueAtom::Integer(sym_two)],
            ),
            (
                "KNC",
                vec![
                    ValueAtom::Identifier(s_ws_x),
                    ValueAtom::Identifier(op_add),
                    ValueAtom::Integer(sym_two),
                ],
            ),
            (
                "KFIG",
                vec![
                    ValueAtom::Figurative(FigurativeValue::Zero),
                    ValueAtom::Identifier(op_add),
                    ValueAtom::Integer(sym_two),
                ],
            ),
        ] {
            let mut e = mk_syn_entry(
                LevelNumber::Constant78,
                DataEntryName::Named(lsym(int, nm)),
                sp,
            );
            e.value = Some(mk_vc(atoms, sp));
            ws.push(e);
        }
    }

    /// Builds synthetic `66 RENAMES` entries exercising empty endpoints and all three `CONSTANT SECTION` residency arms.
    ///
    /// # Arguments
    ///
    /// * `int` - Mutable [`SymbolInterner`].
    /// * `sp` - Synthetic [`SourceSpan`].
    fn build_constant_section_renames_fixture(
        int: &mut SymbolInterner,
        sp: SourceSpan,
    ) -> DataDivision {
        let pic_x = lsym(int, "X");
        let s_f1 = lsym(int, "F1");
        let s_c77 = lsym(int, "C77");
        let mut e_empty66 = mk_syn_entry(
            LevelNumber::Renames66,
            DataEntryName::Named(lsym(int, "R-EMPTY")),
            sp,
        );
        e_empty66.renames = Some(coblang_syntax::ast::RenamesRange {
            from: Vec::new(),
            thru: None,
            span: sp,
        });
        let mut cgrp = mk_syn_entry(
            LevelNumber::Hierarchy(1),
            DataEntryName::Named(lsym(int, "CGRP")),
            sp,
        );
        cgrp.flags.residency = ResidencyKind::ConstantSection;
        let mut f1 = mk_syn_entry(LevelNumber::Hierarchy(2), DataEntryName::Named(s_f1), sp);
        f1.picture = Some((pic_x, sp));
        let mk_ren = |nm: SymbolId, target: SymbolId, res: ResidencyKind| {
            let mut r = mk_syn_entry(LevelNumber::Renames66, DataEntryName::Named(nm), sp);
            r.flags.residency = res;
            r.renames = Some(coblang_syntax::ast::RenamesRange {
                from: vec![target],
                thru: None,
                span: sp,
            });
            r
        };
        let r1 = mk_ren(lsym(int, "R-CS1"), s_f1, ResidencyKind::ConstantSection);
        let r2 = mk_ren(lsym(int, "R-CS2"), s_f1, ResidencyKind::AutomaticOrStatic);
        let mut c77 = mk_syn_entry(LevelNumber::Independent77, DataEntryName::Named(s_c77), sp);
        c77.flags.residency = ResidencyKind::ConstantSection;
        c77.picture = Some((pic_x, sp));
        let grp2 = mk_syn_entry(
            LevelNumber::Hierarchy(1),
            DataEntryName::Named(lsym(int, "GRP2")),
            sp,
        );
        let mut g2 = mk_syn_entry(
            LevelNumber::Hierarchy(2),
            DataEntryName::Named(lsym(int, "G2")),
            sp,
        );
        g2.picture = Some((pic_x, sp));
        let r3 = mk_ren(lsym(int, "R-CS3"), s_c77, ResidencyKind::AutomaticOrStatic);
        DataDivision {
            working_storage: vec![cgrp, f1, e_empty66, r1, r2, c77, grp2, g2, r3],
            ..DataDivision::default()
        }
    }

    /// Exercises `COBOL-60` `SIZE` items, `STRONG` `TYPEDEF` `REDEFINES`, empty `66 RENAMES`, and `CONSTANT SECTION` `RENAMES`.
    ///
    /// # Panics
    ///
    /// Panics if any layout assertion fails.
    #[test]
    fn unit_c60_strong_redefines_and_constant_section_renames() {
        let d60 = DialectConfig::for_dialect(Dialect::Cobol60);
        let (c60_out, _) = solve_src(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. C60T.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 C60-A SIZE IS 4 DIGITS.\n",
            &d60,
        );
        assert_ne!(c60_out.items.len(), 0);

        let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
        let (_, strong_msgs) = solve_src(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. STRT.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 T-STR IS TYPEDEF STRONG PIC 9(4).\n01 GRP-S.\n   02 CHILD-S TYPE T-STR.\n01 BAD-R REDEFINES GRP-S PIC X(4).\n",
            &d2023,
        );
        assert!(strong_msgs.iter().any(|m| m.contains("STRONG")));

        let sp = SourceSpan::new(
            coblang_common::FileId::new(0),
            ByteOffset::ZERO,
            coblang_common::ByteLength::ZERO,
            coblang_common::ExpansionId::ROOT,
        );
        let mut int = SymbolInterner::new();
        let dd = build_constant_section_renames_fixture(&mut int, sp);
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let solved = solve_data_division(
            &dd,
            sc,
            PictureContext::default(),
            &d2023,
            &mut st,
            &mut int,
            &mut sink,
        );
        assert!(solved.is_ok());
    }
}
