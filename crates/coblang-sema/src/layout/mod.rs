//! Data Division level-hierarchy normalization, byte-exact layout, `REDEFINES`, `66 RENAMES`, `OCCURS`/`ODO`, and `VALUE` validation.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Submodule `alignment_and_size` of `layout`.
mod alignment_and_size;
/// Submodule `const_eval` of `layout`.
mod const_eval;
/// Submodule `era_rules` of `layout`.
mod era_rules;
/// Submodule `hierarchy` of `layout`.
mod hierarchy;
/// Submodule `occurs_odo` of `layout`.
mod occurs_odo;
/// Submodule `redefines_and_renames` of `layout`.
mod redefines_and_renames;
/// Submodule `same_as_typedef` of `layout`.
mod same_as_typedef;

use crate::picture::PictureContext;
use crate::symbols::{Condition88List, SymbolTable};
use coblang_common::{DataItemId, FileConnectorId, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, SymbolInterner};
use coblang_hir::{HirConstValue, HirDataItem, HirOccursDim, HirStorageSection, HirType};
use coblang_syntax::ast::{
    DataEntry, GlobalVisibility, OccursClause, SyncAlignment, UsageKind, ValueAtom,
};
use std::collections::BTreeSet;

#[cfg(test)]
use self::alignment_and_size::build_entry_hir_type;
pub use self::era_rules::atom_to_hir_const;
#[cfg(test)]
use self::era_rules::{eval_pic_const_expr, resolve_occurs_key_list};
use self::hierarchy::{dispatch_non_type_role_entry, try_dispatch_type_role_entry};
pub use self::hierarchy::{solve_data_division, solve_data_division_with_preload};
pub use self::occurs_odo::validate_any_numeric_picture;
use self::redefines_and_renames::close_stack_to_level;
use self::same_as_typedef::check_duplicate_clauses;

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

/// Inherited group `USAGE`, `SIGN`, and `(group_sym, group_usage)` tuple passed to `resolve_checked_entry_type`.
type InheritedEntryUsage<'a> = (
    Option<&'a UsageKind>,
    Option<coblang_syntax::ast::SignClause>,
    Option<&'a (Option<SymbolId>, UsageKind)>,
);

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

/// Resolved `OCCURS DEPENDING ON` binding coordinates for `validate_and_bind_odo_object`.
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

#[cfg(test)]
use crate::symbols::{ResolvedSymbol, SymbolCandidate};
#[cfg(test)]
use coblang_common::{ByteOffset, Dialect, LevelNumber, ScaleFactor};
#[cfg(test)]
use coblang_diag::{OdoComplexity, RelaxedSyntaxMode};
#[cfg(test)]
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, HirDecimalSign, HirTableKey, Signedness, TruncationPolicy,
};
#[cfg(test)]
use coblang_syntax::ast::{
    BlankWhenZeroMode, DataDivision, DataEntryName, ExternalLinkage, FigurativeValue,
    JustificationMode, KeyOrder, OccursUpperBound, ResidencyKind, ValueClause,
};

/// Unit tests for `layout`.
#[cfg(test)]
mod tests;
