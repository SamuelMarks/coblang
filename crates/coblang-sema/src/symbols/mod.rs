//! Lexical scope tree, `GLOBAL`/`IS COMMON` visibility, special registers, and qualified path resolution.

/// Submodule `resolution_and_units` of `symbols`.
mod resolution_and_units;
/// Submodule `scope_tree` of `symbols`.
mod scope_tree;

use coblang_common::{DataItemId, FileConnectorId, ProcedureId, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{DiagnosticSink, DialectConfig, SymbolInterner};
use coblang_hir::{HirCondition88, HirConstValue, HirTruthValue, HirType};
use coblang_syntax::ast::GlobalVisibility;
use std::collections::{BTreeMap, BTreeSet};

pub use self::resolution_and_units::{
    is_c_keyword, validate_compilation_group_definitions, validate_main_program_returning_omitted,
    validate_main_program_using_params, validate_procedure_division_labels,
    validate_procedure_section_redefinitions, validate_program_group_definitions,
    validate_program_id_identifier, validate_source_basename_c_keyword,
};

/// Resolved target of a Data Division or `SPECIAL-NAMES` identifier lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedSymbol {
    /// Storage data item or `INDEXED BY` index item (`DataItemId`).
    DataItem(DataItemId),
    /// Level-`88` condition-name index into `conditions_88`.
    Condition88(usize),
    /// Compile-time level-`78` or `01 CONSTANT` value.
    Constant(HirConstValue),
    /// `SPECIAL-NAMES` switch-status condition (`ON STATUS` / `OFF STATUS`).
    SwitchCondition {
        /// Switch slot (`0..=36`).
        switch_index: u8,
        /// Expected switch state (`True` for `ON`, `False` for `OFF`).
        expected: HirTruthValue,
    },
    /// File connector (`FD`/`SD`/`SELECT`).
    File(FileConnectorId),
}

/// Candidate registration inside a [`ScopeSymbols`] table.
#[derive(Debug, Clone)]
pub struct SymbolCandidate {
    /// Resolved entity kind.
    pub target: ResolvedSymbol,
    /// Ordered ancestor qualifier chain (`[parent_group, ..., file_name]`, uppercase symbols).
    pub qualifiers: Vec<SymbolId>,
    /// Visibility to contained nested programs (`Local` vs `Global`).
    pub visibility: GlobalVisibility,
}

/// Section-sensitive paragraph or section lookup query passed to [`SymbolTable::resolve_procedure_in_section`].
#[derive(Debug, Clone, Copy)]
pub struct SectionProcedureLookup {
    /// Current program lexical [`ScopeId`].
    pub scope: ScopeId,
    /// Target paragraph or section symbol.
    pub name: SymbolId,
    /// Explicit `IN`/`OF` section qualifier, if any.
    pub section_qual: Option<SymbolId>,
    /// Enclosing `SECTION` symbol of the referencing statement, if any.
    pub current_section: Option<SymbolId>,
    /// Whether `-Wgoto-section` and `-Wgoto-different-section` flow warnings should be emitted.
    pub emit_goto_warnings: bool,
    /// Reference source span.
    pub span: SourceSpan,
}

/// Registered paragraph or section entry in `PROCEDURE DIVISION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcedureEntry {
    /// Assigned [`ProcedureId`].
    pub id: ProcedureId,
    /// Paragraph or section name symbol.
    pub name: SymbolId,
    /// Optional enclosing `SECTION` name symbol (`None` for section headers or unsectioned paragraphs).
    pub section: Option<SymbolId>,
}

/// Symbol bindings owned by a single program/function/method lexical scope.
#[derive(Debug, Clone, Default)]
pub struct ScopeSymbols {
    /// Scope identifier.
    pub scope_id: Option<ScopeId>,
    /// Optional enclosing parent scope (`Some` for nested programs).
    pub parent_scope: Option<ScopeId>,
    /// Data, condition-88, constant, index, and file candidates keyed by leaf `SymbolId`.
    pub by_name: BTreeMap<SymbolId, Vec<SymbolCandidate>>,
    /// User-defined `SPECIAL-NAMES` `CLASS` names.
    pub custom_classes: BTreeSet<SymbolId>,
    /// Declared `ALPHABET` names.
    pub alphabets: BTreeSet<SymbolId>,
    /// Declared device mnemonics.
    pub device_mnemonics: BTreeSet<SymbolId>,
    /// Mapping from user-defined device mnemonic `SymbolId` to underlying system device `SymbolId`.
    pub device_mnemonic_targets: BTreeMap<SymbolId, SymbolId>,
    /// Optional `(low_value_byte, high_value_byte)` extremes for an active `PROGRAM COLLATING SEQUENCE`.
    pub collating_extremes: Option<(u8, u8)>,
    /// Unknown `ACCEPT FROM` / `DISPLAY UPON` device symbols already diagnosed in this scope.
    pub reported_unknown_devices: std::cell::RefCell<BTreeSet<SymbolId>>,
    /// Contained child program names `(name, ScopeId, is_common)`.
    pub child_programs: Vec<(SymbolId, ScopeId, bool)>,
    /// Procedure Division paragraphs and sections in declaration order.
    pub procedures: Vec<ProcedureEntry>,
}

/// Multi-scope symbol table for a compilation group.
#[derive(Debug, Default)]
pub struct SymbolTable {
    /// Arena of [`ScopeSymbols`] indexed by `ScopeId::as_u32()`.
    scopes: Vec<ScopeSymbols>,
    /// Compilation-group level-`78 ... GLOBAL` constants visible across sibling `PROGRAM-ID` units.
    group_global_constants: BTreeMap<SymbolId, HirConstValue>,
    /// Tracks `(scope, base, qualifiers)` tuples already diagnosed as hard undefined errors.
    reported_undefined: std::cell::RefCell<BTreeSet<(ScopeId, SymbolId, Vec<SymbolId>)>>,
    /// Tracks `(scope, base, qualifiers)` tuples diagnosed inside downgraded unreachable branches (`-Wignored-error`).
    ignored_undefined: std::cell::RefCell<BTreeSet<(ScopeId, SymbolId, Vec<SymbolId>)>>,
    /// `true` while lowering a statically unreachable branch whose errors will be downgraded under `-Wignored-error`.
    in_ignored_branch: std::cell::Cell<bool>,
}

/// ISO C99/C11 reserved keywords disallowed as unescaped `PROGRAM-ID` or source file basenames (`syn_definition/0001..0002`).
const C_KEYWORDS: &[&str] = &[
    "auto", "break", "case", "char", "const", "continue", "default", "do", "double", "else",
    "enum", "extern", "float", "for", "goto", "if", "inline", "int", "long", "register",
    "restrict", "return", "short", "signed", "sizeof", "static", "struct", "switch", "typedef",
    "union", "unsigned", "void", "volatile", "while",
];

/// Dialect policy controlling `PROGRAM-ID` collision checks across [`validate_program_group_definitions`].
#[derive(Clone, Copy)]
struct ProgramDefValidationPolicy {
    /// Whether data-item vs `PROGRAM-ID` collisions should be diagnosed.
    check_data_vs_prog: bool,
    /// Optional strict-ISO standard display label when data-vs-label collisions are rejected (`COBOL 2002`..`COBOL 2023`).
    strict_iso_label_clash: Option<&'static str>,
}

/// Entry-point role of a compiled COBOL program unit (`-x` executable main vs callable module).
#[derive(Debug, Clone, Copy)]
pub enum ProgramEntryRole {
    /// Outermost executable main entry point (`-x`).
    ExecutableMain,
    /// Callable subprogram or dynamically loadable module (`-m`).
    Subprogram,
}

/// Form of the `PROCEDURE DIVISION RETURNING` header clause.
#[derive(Debug, Clone, Copy)]
pub enum ReturningHeaderClause {
    /// Named returning data item or no `OMITTED` keyword.
    NamedOrAbsent,
    /// Explicit `RETURNING OMITTED` / `RETURNING NOTHING`.
    Omitted,
}

/// Data-section placement requirement for a `PROCEDURE DIVISION RETURNING` item.
#[derive(Clone, Copy)]
enum ReturningSectionPolicy {
    /// `PROGRAM-ID`: returning item may reside in `LINKAGE`, `WORKING-STORAGE`, or `LOCAL-STORAGE`.
    AnyDataSection,
    /// `FUNCTION-ID`: returning item must reside in `LINKAGE SECTION`.
    LinkageOnly,
}

/// Shared scope, symbol-table, dialect, and diagnostic context for procedure-label validation.
struct LabelValidationCtx<'a> {
    /// Unit lexical [`ScopeId`].
    scope: ScopeId,
    /// Populated [`SymbolTable`].
    symtab: &'a SymbolTable,
    /// Active [`DialectConfig`].
    dialect: &'a DialectConfig,
    /// Symbol interner.
    interner: &'a SymbolInterner,
    /// Diagnostic sink.
    sink: &'a mut DiagnosticSink,
}

/// Helper alias keeping `HirCondition88` referenced for layout-to-symbol handoff.
pub type Condition88List = Vec<HirCondition88>;

/// Tuple `(opt_name, byte_offset, byte_len, ty, initial_value)` describing one `DEBUG-ITEM` subfield.
type DebugSubfieldSpec = (
    Option<&'static str>,
    u32,
    u32,
    HirType,
    Option<HirConstValue>,
);

#[cfg(test)]
use coblang_common::{ByteLength, ByteOffset, Dialect, DigitCount, LevelNumber, ScaleFactor};
#[cfg(test)]
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, HirDataItem, HirStorageSection, JustifiedSpec,
    Signedness, TruncationPolicy,
};
#[cfg(test)]
use coblang_syntax::ast::{CompilationGroup, CompilationUnit, ProcedureDivision};

/// Unit tests for `symbols`.
#[cfg(test)]
mod tests;
