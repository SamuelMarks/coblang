//! AST-to-HIR lowering pass (desugaring `CORRESPONDING`, `88` conditions, abbreviated relations, and `78` constants).

/// Submodule `arith_and_move_stmts` of `lower_hir`.
mod arith_and_move_stmts;
/// Submodule `context` of `lower_hir`.
mod context;
/// Submodule `control_and_call_stmts` of `lower_hir`.
mod control_and_call_stmts;
/// Submodule `corresponding_and_init` of `lower_hir`.
mod corresponding_and_init;
/// Submodule `expr_and_place` of `lower_hir`.
mod expr_and_place;
/// Submodule `table_sort_and_misc` of `lower_hir`.
mod table_sort_and_misc;

use crate::layout::SolvedDataLayout;
use crate::m8_flow::{
    build_parent_place_with_subscripts, emit_perform_control_loop, resolve_perform_proc_bounds,
};
use crate::picture::PictureContext;
use crate::symbols::{ResolvedSymbol, SymbolTable};
use crate::typecheck::{EditedTargetPolicy, SubscriptArityPolicy, validate_arith_category};
use coblang_common::{
    DataItemId, ProcedureId, ProgramUnitId, ReportId, Result, ScaleFactor, ScopeId, SourceSpan,
    SymbolId,
};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, SymbolInterner};
use coblang_hir::{
    DataCategory, ExceptionCheckMask, HirAlphabetTable, HirBinOp, HirCondition, HirConstValue,
    HirDataItem, HirDecimalSign, HirExpr, HirFileConnector, HirParagraph, HirPlace, HirProgram,
    HirRelOp, HirRounding, HirStmt, HirSwitchSpec, HirTruthValue,
};
use coblang_syntax::ast::{
    ClassCheckKind, Condition, CorrespondingMode, DataDivision, DataRef, DataRefModifier,
    DecimalPointKind, DeviceMnemonicDecl, DivideOrientation, EnvironmentDivision, EventHandlers,
    Expr, NegationMode, PerformControl, ProcedureDivision, ProgramAttributes, ProgramUnit,
    QualifiedName, RoundedTarget, SignCheckKind, SizeErrorHandlers, Stmt, TruthValue, UnaryOp,
};
use std::collections::{BTreeMap, BTreeSet};

use self::arith_and_move_stmts::{
    enter_dead_branch, is_any_length_linkage_item, leave_dead_branch, lower_single_move_target,
    maybe_warn_osvs_arith_expr, register_goto_counter_items,
};
pub use self::context::lower_compilation_group;
use self::context::{
    build_unit_repo_scope_for_parts, count_normal_procedures, create_unit_scope_and_preload,
    lower_unit_body_with_ctx, solve_unit_data_and_files,
};
use self::control_and_call_stmts::{lower_literal_expr, lower_move_corresponding};
use self::corresponding_and_init::{
    expand_bit_item_condition_ref, finalize_hir_program, register_procedures,
};
use self::expr_and_place::lower_one_stmt;
use self::table_sort_and_misc::{
    coerce_to_hir_bit_expr, expand_abbrev_rhs, lower_arith_operand_expr, lower_binary_expr,
    lower_data_expr, map_rel_op, resolve_place_with_policy,
};

/// Canonical names pre-interned once per compilation group for HIR synthesis.
const BUILTIN_SYMBOL_NAMES: &[&str] = &[
    "0",
    "1",
    "ACCEPT",
    "ADD",
    "CALL",
    "COMPUTE",
    "DISPLAY",
    "DIVIDE",
    "MOVE",
    "MULTIPLY",
    "SET",
    "SUBTRACT",
    "NUMERIC",
    "ALPHABETIC",
    "ALPHABETIC-LOWER",
    "ALPHABETIC-UPPER",
    "KANJI",
    "SET",
    "ACCEPT-SCREEN",
    "ALLOCATE",
    "ALTER",
    "CANCEL",
    "CLOSE",
    "COMMIT",
    "CONTINUE",
    "DELETE",
    "ENTRY",
    "EVALUATE",
    "EXCEPTION-OBJECT",
    "EXHIBIT",
    "EXIT",
    "FREE",
    "GENERATE",
    "INITIALIZE",
    "INITIATE",
    "INSPECT",
    "INVOKE",
    "JSON-GENERATE",
    "JSON-PARSE",
    "MCS-STATUS",
    "MERGE",
    "NEXT-SENTENCE",
    "OPEN",
    "RAISE",
    "READ",
    "RECEIVE",
    "RELEASE",
    "RESUME",
    "RETURN",
    "REWRITE",
    "ROLLBACK",
    "SEARCH",
    "SEND",
    "SORT-FILE",
    "SORT-TABLE",
    "START",
    "STRING",
    "SUPPRESS",
    "TERMINATE",
    "TRANSFORM",
    "UNLOCK",
    "UNSTRING",
    "VALIDATE",
    "WAIT",
    "WRITE",
    "XML-GENERATE",
    "XML-PARSE",
];

/// Pre-interned symbol handles used during infallible statement/expression lowering.
pub(crate) struct BuiltinSymbols {
    /// Fallback symbol for `"0"`.
    zero: SymbolId,
    /// Lookup table from canonical name to [`SymbolId`].
    by_name: BTreeMap<&'static str, SymbolId>,
}

/// Distinguishes `FUNCTION-ID` units from `PROGRAM-ID` / `METHOD-ID` units in `lower_unit_parts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActiveUnitRole {
    /// `PROGRAM-ID` or OO `METHOD-ID`.
    ProgramOrMethod,
    /// `FUNCTION-ID` User-Defined Function.
    FunctionUnit,
}

/// Shared group-wide lowering environment passed across compilation units.
pub(crate) struct GroupLowerEnv<'a> {
    /// Monotonic counter for [`ProgramUnitId`].
    pub(crate) next_unit_id: u32,
    /// Active dialect configuration.
    pub(crate) dialect: &'a DialectConfig,
    /// Scoped `>>TURN` and `$SET BOUND`/`SSRANGE` directives across the compilation group.
    pub(crate) turn_directives: &'a [coblang_pp::TurnDirectiveRecord],
    /// Scoped `$SET DPC-IN-DATA` directives across the compilation group.
    pub(crate) dpc_directives: &'a [coblang_pp::DpcInDataRecord],
    /// Pre-scanned group-wide OO classes, interfaces, and functions.
    pub(crate) oo_catalog: crate::m20_xml_json_oo::OoGroupCatalog,
    /// Pre-validated `REPOSITORY` bindings when lowering an OO `METHOD-ID`.
    pub(crate) active_oo_repo: Option<crate::m20_xml_json_oo::OoRepoBindings>,
    /// Enclosing class/compartment metadata when lowering an OO `METHOD-ID`.
    pub(crate) active_oo_method: Option<crate::m20_xml_json_oo::OoActiveMethodEnv>,
    /// Pre-collected `FUNCTION-ID` signatures across the compilation group (`Milestone M12`).
    pub(crate) udf_sigs: BTreeMap<String, crate::intrinsics::UdfUnitSignature>,
    /// Pre-collected uppercase `PROGRAM-ID` external names across the compilation group.
    pub(crate) prog_keys: BTreeSet<String>,
    /// Pre-collected `(param_strong_types, return_strong_type)` signatures keyed by uppercase `PROGRAM-ID` external name.
    pub(crate) prog_strong_sigs: BTreeMap<String, (Vec<Option<String>>, Option<String>)>,
    /// Active compilation unit kind (`ProgramOrMethod` vs `FunctionUnit`).
    pub(crate) unit_role: ActiveUnitRole,
    /// Per-unit `EC-*` exception declaratives indexed by `ProgramUnitId` for nested `GLOBAL` inheritance.
    pub(crate) ec_decl_by_unit: BTreeMap<ProgramUnitId, Vec<coblang_hir::HirEcDeclarativeRule>>,
    /// Per-unit M18 report catalogs indexed by `ProgramUnitId` for nested `IS GLOBAL` inheritance.
    pub(crate) report_cat_by_unit: BTreeMap<ProgramUnitId, crate::m18_report::UnitReportCatalog>,
    /// Accumulated Milestone M13 exception & NIST `DB` debug specifications.
    pub(crate) m13_units: Vec<coblang_hir::HirM13UnitSpec>,
    /// Multi-scope symbol table.
    pub(crate) symtab: SymbolTable,
    /// Pre-interned builtin symbols.
    pub(crate) builtins: BuiltinSymbols,
    /// Shared symbol interner.
    pub(crate) interner: &'a mut SymbolInterner,
    /// Compiler diagnostic sink.
    pub(crate) sink: &'a mut DiagnosticSink,
}

/// AST parts for a single program-like body (`PROGRAM-ID`, `FUNCTION-ID`, or `METHOD-ID`).
pub(crate) struct UnitAstSlice<'a> {
    /// Unit name symbol.
    pub(crate) name: SymbolId,
    /// `PROGRAM-ID` lifecycle attributes (`RECURSIVE`, `INITIAL`).
    pub(crate) attrs: ProgramAttributes,
    /// Optional `OPTIONS. DEFAULT ROUNDED` mode symbol.
    pub(crate) default_rounded: Option<SymbolId>,
    /// Optional `OPTIONS. ARITHMETIC IS ...` intermediate precision mode.
    pub(crate) arithmetic_mode: Option<coblang_syntax::ast::ArithmeticMode>,
    /// Environment division.
    pub(crate) env: &'a EnvironmentDivision,
    /// Data division.
    pub(crate) data: &'a DataDivision,
    /// Procedure division.
    pub(crate) proc_div: &'a ProcedureDivision,
    /// Unit span.
    pub(crate) span: SourceSpan,
}

/// Pending traversal frame when lowering a root `ProgramUnit` and its nested subprograms.
struct ProgramTreeFrame<'a> {
    /// AST program unit to lower.
    unit: &'a ProgramUnit,
    /// Optional `(parent_node_index, parent_scope_id)` for contained subprograms.
    parent_info: Option<(usize, ScopeId)>,
    /// Inherited `CONFIGURATION SECTION` when an inner subprogram omits `ENVIRONMENT DIVISION`.
    inherited_cfg: Option<&'a coblang_syntax::ast::ConfigurationSection>,
}

/// Tuple bundling solved `SPECIAL-NAMES`, `PictureContext`, data layout, and file connectors.
type SolvedUnitDataAndFiles = (
    crate::special_names_hir::LoweredSpecialNames,
    PictureContext,
    SolvedDataLayout,
    Vec<HirFileConnector>,
);

/// Lowers a single unit's divisions into a [`HirProgram`].
///
/// # Arguments
///
/// * `parts` - [`UnitAstSlice`] containing divisions.
/// * `parent_hir` - Optional enclosing parent [`HirProgram`] for nested `IS GLOBAL` inheritance.
/// * `env` - Group lowering environment.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if layout solving, repository binding, or body lowering fails.
pub(crate) fn lower_unit_parts(
    parts: &UnitAstSlice<'_>,
    parent_hir: Option<&HirProgram>,
    env: &mut GroupLowerEnv<'_>,
) -> Result<HirProgram> {
    let (normalized_proc_opt, goto_counters) =
        crate::m09a_verbs::normalize_proc_entries_and_gotos(parts.proc_div, env.interner);
    let effective_proc = normalized_proc_opt.as_ref().unwrap_or(parts.proc_div);
    let effective_parts = UnitAstSlice {
        proc_div: effective_proc,
        ..*parts
    };
    let parts = &effective_parts;

    let unit_id = ProgramUnitId::new(env.next_unit_id);
    env.next_unit_id = env.next_unit_id.saturating_add(1);
    let (scope, preloaded) = create_unit_scope_and_preload(parent_hir, &mut env.symtab);
    let (sn_tables, pic_ctx, mut layout, mut files) =
        solve_unit_data_and_files(parts, unit_id, scope, preloaded, env)?;
    register_goto_counter_items(&goto_counters, scope, &mut layout, &mut env.symtab);
    let section_ends = register_procedures(parts.proc_div, scope, &mut env.symtab);
    crate::symbols::validate_procedure_section_redefinitions(
        parts.proc_div,
        env.interner,
        env.sink,
    );
    let normal_proc_cnt = count_normal_procedures(parts.proc_div);
    let fallthrough_limit_pid =
        (!parts.proc_div.declaratives.is_empty()).then_some(ProcedureId::new(normal_proc_cnt));
    let inherited_decls: &[coblang_hir::HirDeclarativeRule] =
        parent_hir.map_or(&[], |p| &p.declaratives);
    let declaratives = crate::m14_fileio::build_unit_declarative_rules(
        &parts.proc_div.declaratives,
        normal_proc_cnt,
        inherited_decls,
        &files,
        (unit_id, scope, &env.symtab, env.interner, env.sink),
    );

    let reports: Vec<(ReportId, SymbolId)> = parts
        .data
        .report_section
        .iter()
        .enumerate()
        .map(|(i, rd)| (ReportId::new(u32::try_from(i).unwrap_or(0)), rd.report_name))
        .collect();

    let unit_oo_repo = match &env.active_oo_repo {
        Some(r) => r.clone(),
        None => crate::m20_xml_json_oo::validate_and_bind_repository(
            parts.env,
            &env.oo_catalog,
            env.interner,
            env.sink,
        ),
    };
    let repo_scope = build_unit_repo_scope_for_parts(parts, env);
    let inherited_report_cat = parent_hir.and_then(|p| env.report_cat_by_unit.get(&p.id));
    let report_catalog = crate::m18_report::build_unit_report_catalog(
        parts.data,
        parts.proc_div,
        normal_proc_cnt,
        inherited_report_cat,
        env.interner,
        env.sink,
    );
    let screen_catalog =
        crate::m19_screen::build_unit_screen_catalog(parts.env, parts.data, env.interner);

    let body_res = lower_unit_body_with_ctx(
        parts,
        parent_hir,
        (unit_id, scope, normal_proc_cnt, pic_ctx),
        (&mut layout, &mut files, &declaratives, &section_ends),
        (&sn_tables, &repo_scope, &unit_oo_repo),
        (report_catalog, &screen_catalog),
        env,
    );
    let (report_plans, screen_plans, screen_special_regs, entry_statements, procedures) = body_res?;

    Ok(finalize_hir_program(
        parts,
        (unit_id, scope, pic_ctx, fallthrough_limit_pid),
        sn_tables,
        layout,
        files,
        (
            reports,
            report_plans,
            screen_plans,
            screen_special_regs,
            entry_statements,
            procedures,
            declaratives,
        ),
        env,
    ))
}

/// Tuple bundling unit body output artifacts (`report_plans`, `screen_plans`, `screen_special_regs`, `entry_statements`, `procedures`).
type LoweredUnitBodyArtifacts = (
    Vec<coblang_hir::HirReportPlan>,
    Vec<coblang_hir::HirScreenPlan>,
    coblang_hir::HirScreenSpecialRegs,
    Vec<HirStmt>,
    Vec<HirParagraph>,
);

/// Tuple bundling lowered body/declarative/report/screen collections for [`finalize_hir_program`].
type FinalizeProgramCollections = (
    Vec<(ReportId, SymbolId)>,
    Vec<coblang_hir::HirReportPlan>,
    Vec<coblang_hir::HirScreenPlan>,
    coblang_hir::HirScreenSpecialRegs,
    Vec<HirStmt>,
    Vec<HirParagraph>,
    Vec<coblang_hir::HirDeclarativeRule>,
);

/// Resolves a slice of AST [`coblang_syntax::ast::UsingParam`]s against `linkage` and `symtab`.
///
/// # Arguments
///
/// * `using_params` - AST `USING` formal parameter declarations.
/// * `linkage` - Parsed `LINKAGE SECTION` entries.
/// * `scope` - Program lexical scope.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(crate) fn resolve_using_param_slice(
    using_params: &[coblang_syntax::ast::UsingParam],
    linkage: &[coblang_syntax::ast::DataEntry],
    scope: ScopeId,
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Vec<coblang_hir::HirUsingParam> {
    use coblang_hir::{
        HirParamLengthMode, HirParamOptionality, HirParamSource, HirPassingMode, HirUsingParam,
    };
    use coblang_syntax::ast::{DataEntryName, LengthVariability, ParamOptionality, PassingMode};

    let any_len_syms: BTreeSet<SymbolId> = linkage
        .iter()
        .filter(|e| {
            matches!(
                e.flags.length_mode,
                LengthVariability::AnyLength | LengthVariability::AnyNumeric
            )
        })
        .filter_map(|e| match e.name {
            DataEntryName::Named(s) => Some(s),
            DataEntryName::Filler => None,
        })
        .collect();

    let mut using_out = Vec::with_capacity(using_params.len());
    for up in using_params {
        if let Some(ResolvedSymbol::DataItem(item)) =
            symtab.resolve_symbol(scope, up.name, &[], up.span, interner, sink)
        {
            let mode = match up.mode {
                PassingMode::ByReference => HirPassingMode::ByReference,
                PassingMode::ByContent => HirPassingMode::ByContent,
                PassingMode::ByValue => HirPassingMode::ByValue,
            };
            let optionality = match up.optionality {
                ParamOptionality::Required => HirParamOptionality::Required,
                ParamOptionality::Optional => HirParamOptionality::Optional,
            };
            let length_mode = if any_len_syms.contains(&up.name) {
                if up.mode != PassingMode::ByReference {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(up.span),
                        String::from("ANY LENGTH items may only be BY REFERENCE formal parameters"),
                    ));
                }
                HirParamLengthMode::AnyLength
            } else {
                HirParamLengthMode::Fixed
            };
            using_out.push(HirUsingParam {
                source: HirParamSource::Using,
                mode,
                optionality,
                length_mode,
                item,
                span: up.span,
            });
        }
    }
    using_out
}

/// Controls whether `lower_one_stmt` appends post-statement `HirStmt::CheckException` nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StmtExceptionCheckPolicy {
    /// Unit has no `EC-*` declaratives, `>>TURN` directives, or CLI `-fec=` flags.
    None,
    /// Emit `CheckException` after elementary statements capable of raising `EC-*`.
    EmitChecks,
}

/// Shared unit-lowering context.
pub(crate) struct UnitLowerCtx<'a> {
    /// Active program scope.
    pub(crate) scope: ScopeId,
    /// Unit `PROGRAM-ID` / `FUNCTION-ID` / `METHOD-ID` symbol.
    pub(crate) unit_name: SymbolId,
    /// Original spelling of `unit_name` for `EXCEPTION-LOCATION`.
    pub(crate) unit_orig_name: String,
    /// `true` when lowering a `FUNCTION-ID` unit.
    pub(crate) is_function_unit: bool,
    /// Default `ROUNDED` mode from `OPTIONS. DEFAULT ROUNDED` (or `NearestAwayFromZero`).
    pub(crate) default_rounding: HirRounding,
    /// Solved Data Division layout (mutable to allow compiler-synthesized temporaries).
    pub(crate) layout: &'a mut SolvedDataLayout,
    /// Parsed `LINKAGE SECTION` AST entries (for `ANY LENGTH` resolution on `ENTRY ... USING`).
    pub(crate) linkage_entries: &'a [coblang_syntax::ast::DataEntry],
    /// Resolved unit file connectors (mutable for `WRITE ... ADVANCING` print-mode promotion).
    pub(crate) files: &'a mut [HirFileConnector],
    /// Active local and inherited `GLOBAL` file `DECLARATIVES` rules.
    pub(crate) declaratives: &'a [coblang_hir::HirDeclarativeRule],
    /// Symbol table.
    pub(crate) symtab: &'a SymbolTable,
    /// Pre-interned builtin symbols.
    builtins: &'a BuiltinSymbols,
    /// Active dialect configuration.
    pub(crate) dialect: &'a DialectConfig,
    /// Scoped `>>TURN` and `$SET BOUND`/`SSRANGE` directives.
    pub(crate) turn_directives: &'a [coblang_pp::TurnDirectiveRecord],
    /// Scoped `$SET DPC-IN-DATA` directives.
    pub(crate) dpc_directives: &'a [coblang_pp::DpcInDataRecord],
    /// Active `SPECIAL-NAMES` picture context.
    pub(crate) pic_ctx: PictureContext,
    /// Active `SPECIAL-NAMES. DECIMAL-POINT` mode.
    pub(crate) decimal_point: DecimalPointKind,
    /// Group-wide `FUNCTION-ID` signature table (`Milestone M12`).
    pub(crate) udf_sigs: &'a BTreeMap<String, crate::intrinsics::UdfUnitSignature>,
    /// Group-wide `PROGRAM-ID` `(param_strong_types, return_strong_type)` table.
    pub(crate) prog_strong_sigs: &'a BTreeMap<String, (Vec<Option<String>>, Option<String>)>,
    /// Unit `REPOSITORY` intrinsic/UDF resolution scope (`Milestone M12`).
    pub(crate) repo_scope: &'a crate::intrinsics::UnitRepositoryScope,
    /// Group-wide OO classes, interfaces, and functions catalog.
    pub(crate) oo_catalog: &'a crate::m20_xml_json_oo::OoGroupCatalog,
    /// Unit `REPOSITORY` class/interface bindings.
    pub(crate) oo_repo: &'a crate::m20_xml_json_oo::OoRepoBindings,
    /// Enclosing `METHOD-ID` context if inside an OO method.
    pub(crate) oo_method: Option<&'a crate::m20_xml_json_oo::OoActiveMethodEnv>,
    /// Unit M18 `REPORT SECTION` catalog.
    pub(crate) report_catalog: &'a crate::m18_report::UnitReportCatalog,
    /// Unit M19 `SCREEN SECTION` catalog.
    pub(crate) screen_catalog: &'a crate::m19_screen::UnitScreenCatalog,
    /// Compiled `SPECIAL-NAMES. ALPHABET` tables.
    pub(crate) alphabets: &'a [HirAlphabetTable],
    /// Optional `PROGRAM COLLATING SEQUENCE` index into `alphabets`.
    pub(crate) prog_collating_seq: Option<usize>,
    /// Compiled `SPECIAL-NAMES` switches.
    pub(crate) switches: &'a [HirSwitchSpec],
    /// Declared `SPECIAL-NAMES` device mnemonic aliases.
    pub(crate) device_map: &'a [DeviceMnemonicDecl],
    /// Declared `SPECIAL-NAMES. XML-SCHEMA` mnemonic mappings (`Phase G5`).
    pub(crate) xml_schemas: &'a [coblang_syntax::ast::XmlSchemaDecl],
    /// File connector symbols declared with `WITH LOCK ON MULTIPLE RECORDS`.
    pub(crate) multi_record_lock_files: BTreeSet<SymbolId>,
    /// `PERFORM`-expanded end `ProcedureId` per registered procedure.
    pub(crate) section_ends: &'a [ProcedureId],
    /// Exclusive upper bound of non-declarative `ProcedureId`s (`Milestone M13`).
    pub(crate) normal_proc_cnt: u32,
    /// Whether currently lowering `DECLARATIVES` vs normal procedure body (`Milestone M13`).
    pub(crate) decl_region: crate::m13_exceptions::DeclarativeRegion,
    /// Active paragraph/section label (`""`, `"PARA"`, or `"PARA OF SEC"`) for `EXCEPTION-LOCATION`.
    pub(crate) active_proc_label: String,
    /// Unit-scoped `(byte_offset, HirSetTurnStmt)` directives in source order (`Milestone M13`).
    pub(crate) unit_turns: Vec<(u32, coblang_hir::HirSetTurnStmt)>,
    /// Next unemitted index into `unit_turns`.
    pub(crate) turn_cursor: usize,
    /// Whether to emit post-statement `HirStmt::CheckException` (`Milestone M13`).
    pub(crate) stmt_ec_policy: StmtExceptionCheckPolicy,
    /// Data items referenced anywhere in the `PROCEDURE DIVISION` (`syn_misc/0087`).
    pub(crate) referenced_items: BTreeSet<DataItemId>,
    /// Data items bound via `ENTRY ... USING` or `SET ADDRESS OF` (`syn_misc/0087`).
    pub(crate) bound_items: BTreeSet<DataItemId>,
    /// Symbol interner (mutable for dynamic table count literal interning).
    pub(crate) interner: &'a mut SymbolInterner,
    /// Diagnostic sink.
    pub(crate) sink: &'a mut DiagnosticSink,
}

/// Borrowed AST components of an `ADD` statement.
struct AddParts<'a> {
    /// Standard vs `CORRESPONDING`.
    mode: CorrespondingMode,
    /// Summand expressions.
    operands: &'a [Expr],
    /// Optional `TO b GIVING` middle operand.
    to_giving_mid: Option<&'a Expr>,
    /// In-place `TO` targets.
    to_targets: &'a [RoundedTarget],
    /// `GIVING` targets.
    giving_targets: &'a [RoundedTarget],
    /// Size error handlers.
    size_error: &'a SizeErrorHandlers,
    /// Statement span.
    span: SourceSpan,
}

/// Borrowed AST components of a `SUBTRACT` statement.
struct SubtractParts<'a> {
    /// Standard vs `CORRESPONDING`.
    mode: CorrespondingMode,
    /// Subtrahend expressions.
    subtrahends: &'a [Expr],
    /// Optional `FROM b GIVING` minuend operand.
    from_giving_minuend: Option<&'a Expr>,
    /// In-place `FROM` targets.
    from_targets: &'a [RoundedTarget],
    /// `GIVING` targets.
    giving_targets: &'a [RoundedTarget],
    /// Size error handlers.
    size_error: &'a SizeErrorHandlers,
    /// Statement span.
    span: SourceSpan,
}

/// Borrowed AST components of a `MULTIPLY` statement.
struct MultiplyParts<'a> {
    /// Multiplicand expression.
    lhs: &'a Expr,
    /// Optional `BY b GIVING` multiplier expression.
    rhs: Option<&'a Expr>,
    /// In-place `BY` targets.
    by_targets: &'a [RoundedTarget],
    /// `GIVING` targets.
    giving_targets: &'a [RoundedTarget],
    /// Size error handlers.
    size_error: &'a SizeErrorHandlers,
    /// Statement span.
    span: SourceSpan,
}

/// Borrowed AST components of a `DIVIDE` statement.
struct DivideParts<'a> {
    /// `INTO` vs `BY` orientation.
    orientation: DivideOrientation,
    /// First operand expression.
    lhs: &'a Expr,
    /// Optional second operand expression (`GIVING` forms).
    rhs: Option<&'a Expr>,
    /// In-place `INTO` targets.
    into_targets: &'a [RoundedTarget],
    /// `GIVING` targets.
    giving_targets: &'a [RoundedTarget],
    /// Optional `REMAINDER` destination.
    remainder: Option<&'a DataRef>,
    /// Size error handlers.
    size_error: &'a SizeErrorHandlers,
    /// Statement span.
    span: SourceSpan,
}

/// Lowers a slice of AST [`Stmt`]s into `out`.
///
/// # Arguments
///
/// * `stmts` - AST statement list.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_stmt_slice(stmts: &[Stmt], out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    for stmt in stmts {
        lower_one_stmt(stmt, out, ctx);
    }
}

/// Appends a [`HirStmt::HighLevelOp`] with pre-interned `tag`.
///
/// # Arguments
///
/// * `tag` - Canonical builtin verb key.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn push_high_op(
    tag: &'static str,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &UnitLowerCtx<'_>,
) {
    out.push(HirStmt::HighLevelOp {
        verb: ctx.builtins.get(tag),
        span,
    });
}

/// Lowers `MOVE` and `MOVE CORRESPONDING` statements.
///
/// # Arguments
///
/// * `mode` - `Standard` vs `Corresponding`.
/// * `source` - Source expression.
/// * `targets` - Destination references.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_move_stmt(
    mode: CorrespondingMode,
    source: &Expr,
    targets: &[DataRef],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if mode == CorrespondingMode::Corresponding {
        lower_move_corresponding(source, targets, span, out, ctx);
        return;
    }
    let (src_hir, src_cat) = lower_expr_with_cat(source, ctx);
    let emit_src = if targets.len() > 1
        && let HirExpr::Place(ref src_pl) = src_hir
        && !matches!(src_pl.effective_ty, coblang_hir::HirType::Group { .. })
        && !ctx.layout.pic_l_depending.contains_key(&src_pl.item)
        && !is_any_length_linkage_item(src_pl.item, ctx)
    {
        let tmp_pl = crate::m8_flow::alloc_temp_place(src_pl.effective_ty.clone(), span, ctx);
        out.push(HirStmt::Move {
            src: src_hir.clone(),
            dst: tmp_pl.clone(),
            span,
        });
        HirExpr::Place(tmp_pl)
    } else {
        src_hir.clone()
    };
    let src_strong = crate::typecheck::resolve_hir_expr_strong_type(
        &src_hir,
        &ctx.layout.items,
        ctx.udf_sigs,
        ctx.interner,
    );
    let src_info = LoweredMoveSource {
        source,
        src_hir: &src_hir,
        src_cat,
        emit_src: &emit_src,
        src_strong: src_strong.as_deref(),
    };
    for dst_ref in targets {
        lower_single_move_target(&src_info, dst_ref, span, out, ctx);
    }
}

/// Pre-lowered source expression, category, temporary copy, and strong typedef tag shared across `MOVE` targets.
struct LoweredMoveSource<'a> {
    /// Original AST source expression.
    source: &'a Expr,
    /// Lowered HIR source expression.
    src_hir: &'a HirExpr,
    /// Source [`DataCategory`].
    src_cat: DataCategory,
    /// Emitted HIR source expression (aliased through a temp place for multi-target `MOVE`s).
    emit_src: &'a HirExpr,
    /// Optional strong typedef name on the source.
    src_strong: Option<&'a str>,
}

/// Executes `f` inside a statically unreachable branch, downgrading emitted errors under
/// `WarningGroup::IgnoredError` unless `-fno-remove-unreachable` is active.
///
/// # Arguments
///
/// * `ctx` - Unit lowering context.
/// * `f` - Closure lowering the unreachable statement slice.
pub(crate) fn run_in_dead_branch<F: FnOnce(&mut UnitLowerCtx<'_>)>(
    ctx: &mut UnitLowerCtx<'_>,
    f: F,
) {
    let saved = enter_dead_branch(ctx);
    f(ctx);
    leave_dead_branch(ctx, saved);
}

/// Lowers out-of-line `PERFORM p1 [THRU p2]` statements.
///
/// # Arguments
///
/// * `start` - Start procedure reference.
/// * `thru` - Optional end procedure reference.
/// * `control` - Loop control specification.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_perform_out_of_line(
    start: &QualifiedName,
    thru: Option<&QualifiedName>,
    control: &PerformControl,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if let Some((sp_id, ep_id)) = resolve_perform_proc_bounds(start, thru, ctx) {
        let range_stmt = HirStmt::PerformRange {
            start_proc: sp_id,
            end_proc: ep_id,
            span,
        };
        emit_perform_control_loop(control, vec![range_stmt], span, out, ctx);
    } else {
        emit_perform_control_loop(control, Vec::new(), span, out, ctx);
    }
}

/// Returns `true` when IBM OS/VS intermediate arithmetic rules (`-farithmetic-osvs`) are active.
///
/// # Arguments
///
/// * `dialect` - Active [`DialectConfig`].
#[must_use]
pub(crate) fn is_arithmetic_osvs(dialect: &DialectConfig) -> bool {
    let default_disp = if dialect.base_dialect == coblang_common::Dialect::Ibm {
        coblang_diag::FeatureDisposition::Ok
    } else {
        coblang_diag::FeatureDisposition::Error
    };
    dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::ArithmeticOsvs)
        .copied()
        .unwrap_or(default_disp)
        == coblang_diag::FeatureDisposition::Ok
}

/// Builds a direct unsubscripted [`HirPlace`] for an elementary [`HirDataItem`].
///
/// # Arguments
///
/// * `item` - Resolved data item.
/// * `span` - Reference span.
#[must_use]
pub(crate) fn simple_place_for_item(item: &HirDataItem, span: SourceSpan) -> HirPlace {
    HirPlace {
        item: item.id,
        static_offset: item.byte_offset,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: item.ty.clone(),
        check_mask: ExceptionCheckMask::NONE,
        span,
    }
}

/// Lowers and typechecks an AST [`Expr`], returning `(HirExpr, DataCategory)`.
///
/// # Arguments
///
/// * `expr` - AST expression.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_expr_with_cat(
    expr: &Expr,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    match expr {
        Expr::Literal { atom, span } => lower_literal_expr(atom, *span, ctx),
        Expr::Data(dref) => lower_data_expr(dref, ctx),
        Expr::Unary { op, operand, span } => {
            if *op == UnaryOp::BitNot {
                let (inner, cat) = lower_expr_with_cat(operand, ctx);
                if cat == DataCategory::BooleanBit
                    && let Some(bit_op) = coerce_to_hir_bit_expr(inner, *span, ctx.interner)
                {
                    return (
                        HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
                            coblang_hir::HirBitExpr::Not {
                                operand: Box::new(bit_op),
                                span: *span,
                            },
                        )))),
                        DataCategory::BooleanBit,
                    );
                }
            }
            let (inner, cat) = lower_arith_operand_expr(operand, ctx);
            if let Some(st) = crate::typecheck::resolve_hir_expr_strong_type(
                &inner,
                &ctx.layout.items,
                ctx.udf_sigs,
                ctx.interner,
            ) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(operand.span()),
                    format!("STRONG TYPEDEF '{st}' item is not permitted in arithmetic expression"),
                ));
            }
            validate_arith_category(
                cat,
                EditedTargetPolicy::StrictNumeric,
                operand.span(),
                ctx.sink,
            );
            match op {
                UnaryOp::Plus => (inner, DataCategory::Numeric),
                UnaryOp::Minus => (HirExpr::Neg(Box::new(inner)), DataCategory::Numeric),
                UnaryOp::BitNot => {
                    let mask_sym = ctx
                        .interner
                        .intern("4294967295")
                        .unwrap_or(ctx.builtins.zero);
                    let mask = HirExpr::Const {
                        value: HirConstValue::Decimal {
                            text: mask_sym,
                            scale: ScaleFactor::ZERO,
                            sign: HirDecimalSign::UnsignedOrEmbedded,
                        },
                        span: *span,
                    };
                    (
                        HirExpr::Binary {
                            op: HirBinOp::BitXor,
                            lhs: Box::new(inner),
                            rhs: Box::new(mask),
                            span: *span,
                        },
                        DataCategory::Numeric,
                    )
                }
            }
        }
        Expr::Binary {
            op, lhs, rhs, span, ..
        } => lower_binary_expr(*op, lhs, rhs, *span, ctx),
        Expr::FunctionCall {
            name,
            syntax,
            args,
            refmod,
            span,
        } => crate::intrinsics::lower_m12_function_call(
            *name,
            *syntax,
            args,
            refmod.as_ref(),
            *span,
            ctx,
        ),
        Expr::InlineInvoke {
            receiver,
            method,
            args,
            span,
        } => crate::m20_xml_json_oo::lower_inline_invoke_expr(receiver, *method, args, *span, ctx),
    }
}

/// Resolves an AST [`DataRef`] into a [`HirPlace`], validating subscripts & reference modification.
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `ctx` - Unit lowering context.
pub(crate) fn resolve_place(dref: &DataRef, ctx: &mut UnitLowerCtx<'_>) -> Option<HirPlace> {
    let policy = if dref.modifier == DataRefModifier::Plain {
        SubscriptArityPolicy::RequireAllSubscripts
    } else {
        SubscriptArityPolicy::AllowUnsubscriptedTable
    };
    resolve_place_with_policy(dref, policy, ctx)
}

/// Resolves a [`DataRef`] into a [`HirPlace`] while permitting zero subscripts on `OCCURS` table items.
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `ctx` - Unit lowering context.
pub(crate) fn resolve_place_allow_table(
    dref: &DataRef,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirPlace> {
    resolve_place_with_policy(dref, SubscriptArityPolicy::AllowUnsubscriptedTable, ctx)
}

/// Lowers and desugars an AST [`Condition`] (including `88` condition-names and abbreviated relations!).
///
/// # Arguments
///
/// * `cond` - AST condition.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_condition(cond: &Condition, ctx: &mut UnitLowerCtx<'_>) -> HirCondition {
    match cond {
        Condition::BooleanConst { value, .. } => HirCondition::BoolConst(match value {
            TruthValue::True => HirTruthValue::True,
            TruthValue::False => HirTruthValue::False,
        }),
        Condition::Not { inner, .. } => HirCondition::Not(Box::new(lower_condition(inner, ctx))),
        Condition::And { lhs, rhs, .. } => HirCondition::And(
            Box::new(lower_condition(lhs, ctx)),
            Box::new(lower_condition(rhs, ctx)),
        ),
        Condition::Xor { lhs, rhs, .. } => HirCondition::Xor(
            Box::new(lower_condition(lhs, ctx)),
            Box::new(lower_condition(rhs, ctx)),
        ),
        Condition::Or { lhs, rhs, .. } => HirCondition::Or(
            Box::new(lower_condition(lhs, ctx)),
            Box::new(lower_condition(rhs, ctx)),
        ),
        Condition::ConditionRef(dref) => expand_condition_ref(dref, ctx),
        Condition::OmittedCheck {
            target, polarity, ..
        } => {
            let item = resolve_place(target, ctx).map_or(DataItemId::new(0), |pl| pl.item);
            apply_polarity(HirCondition::Omitted { item }, *polarity)
        }
        Condition::SignCheck {
            subject,
            polarity,
            sign,
            span,
        } => {
            let (sub_h, sub_cat) = lower_expr_with_cat(subject, ctx);
            validate_arith_category(sub_cat, EditedTargetPolicy::StrictNumeric, *span, ctx.sink);
            let zero_expr = HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: ctx.builtins.get("0"),
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span: *span,
            };
            let op = match sign {
                SignCheckKind::Positive => HirRelOp::Gt,
                SignCheckKind::Negative => HirRelOp::Lt,
                SignCheckKind::Zero => HirRelOp::Eq,
            };
            apply_polarity(
                HirCondition::Compare {
                    op,
                    lhs: sub_h,
                    rhs: zero_expr,
                },
                *polarity,
            )
        }
        Condition::ClassCheck {
            subject,
            polarity,
            class,
            ..
        } => {
            let (sub_h, _) = lower_expr_with_cat(subject, ctx);
            let cls_sym = match class {
                ClassCheckKind::Numeric => ctx.builtins.get("NUMERIC"),
                ClassCheckKind::Alphabetic => {
                    if ctx.dialect.base_dialect.is_pre_cobol85() {
                        let fallback_sym = ctx.builtins.get("ALPHABETIC-UPPER");
                        ctx.interner
                            .intern("ALPHABETIC-PRE85")
                            .unwrap_or(fallback_sym)
                    } else {
                        ctx.builtins.get("ALPHABETIC")
                    }
                }
                ClassCheckKind::AlphabeticLower => ctx.builtins.get("ALPHABETIC-LOWER"),
                ClassCheckKind::AlphabeticUpper => ctx.builtins.get("ALPHABETIC-UPPER"),
                ClassCheckKind::Kanji => ctx.builtins.get("KANJI"),
                ClassCheckKind::Custom(sym) => *sym,
            };
            apply_polarity(
                HirCondition::ClassCheck {
                    expr: sub_h,
                    class_name: cls_sym,
                },
                *polarity,
            )
        }
        Condition::Relation {
            subject, op, rhs, ..
        } => {
            let (sub_h, _) = lower_expr_with_cat(subject, ctx);
            maybe_warn_osvs_arith_expr(&sub_h, subject.span(), ctx);
            let mut active_op = map_rel_op(*op);
            expand_abbrev_rhs(&sub_h, &mut active_op, rhs, ctx)
        }
    }
}

/// Expands a level-`88` or `SWITCH` condition-name reference into a [`HirCondition`]!
///
/// # Arguments
///
/// * `dref` - Condition-name reference.
/// * `ctx` - Unit lowering context.
pub(crate) fn expand_condition_ref(dref: &DataRef, ctx: &mut UnitLowerCtx<'_>) -> HirCondition {
    let Some(res) = ctx.symtab.resolve_symbol(
        ctx.scope,
        dref.name.base,
        &dref.name.qualifiers,
        dref.span,
        ctx.interner,
        ctx.sink,
    ) else {
        return HirCondition::BoolConst(HirTruthValue::False);
    };
    match res {
        ResolvedSymbol::Condition88(idx) => {
            if let Some(rm) = &dref.refmod {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(rm.span),
                    String::from("condition-name cannot be reference modified"),
                ));
            }
            let (parent_id, ranges) = ctx
                .layout
                .conditions_88
                .get(idx)
                .map_or((DataItemId::new(0), Vec::new()), |c88| {
                    (c88.parent_item, c88.ranges.clone())
                });
            let parent_pl = build_parent_place_with_subscripts(parent_id, dref, ctx);
            let parent_expr = HirExpr::Place(parent_pl);
            let mut combined: Option<HirCondition> = None;
            for (lo, hi_opt) in &ranges {
                let lo_e = HirExpr::Const {
                    value: lo.clone(),
                    span: dref.span,
                };
                let pred = if let Some(hi) = hi_opt {
                    let hi_e = HirExpr::Const {
                        value: hi.clone(),
                        span: dref.span,
                    };
                    HirCondition::And(
                        Box::new(HirCondition::Compare {
                            op: HirRelOp::Ge,
                            lhs: parent_expr.clone(),
                            rhs: lo_e,
                        }),
                        Box::new(HirCondition::Compare {
                            op: HirRelOp::Le,
                            lhs: parent_expr.clone(),
                            rhs: hi_e,
                        }),
                    )
                } else {
                    HirCondition::Compare {
                        op: HirRelOp::Eq,
                        lhs: parent_expr.clone(),
                        rhs: lo_e,
                    }
                };
                combined = Some(match combined {
                    None => pred,
                    Some(acc_cond) => HirCondition::Or(Box::new(acc_cond), Box::new(pred)),
                });
            }
            combined.unwrap_or(HirCondition::BoolConst(HirTruthValue::False))
        }
        ResolvedSymbol::SwitchCondition {
            switch_index,
            expected,
        } => HirCondition::Switch {
            switch_index,
            expected,
        },
        ResolvedSymbol::DataItem(item_id)
            if ctx
                .layout
                .items
                .get(item_id.as_u32() as usize)
                .is_some_and(|it| matches!(it.ty, coblang_hir::HirType::Bit { .. })) =>
        {
            expand_bit_item_condition_ref(dref, ctx)
        }
        _ => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                String::from(
                    "data item cannot be used directly as a boolean condition without an operator",
                ),
            ));
            HirCondition::BoolConst(HirTruthValue::False)
        }
    }
}

/// Unpacks a `B"..."` or `BX"..."` packed byte slice into left-to-right `'0'`/`'1'` ASCII bit characters.
///
/// # Arguments
///
/// * `bytes` - Packed big-endian byte slice produced by `coblang-syntax` lexer.
/// * `prefix` - `StringPrefix::BitB` or `StringPrefix::BitHexBX`.
/// * `span` - Literal token span (used to recover exact bit/nibble count).
#[must_use]
pub(crate) fn unpack_bit_literal_chars(
    bytes: &[u8],
    prefix: coblang_syntax::StringPrefix,
    span: SourceSpan,
) -> Vec<u8> {
    if bytes.is_empty() {
        return vec![b'0'];
    }
    let max_bits = bytes.len().saturating_mul(8);
    let min_bits = match prefix {
        coblang_syntax::StringPrefix::BitHexBX => max_bits.saturating_sub(4).max(1),
        _ => max_bits.saturating_sub(7).max(1),
    };
    let raw_span_len = span.len.as_u32() as usize;
    let est_bits = match prefix {
        coblang_syntax::StringPrefix::BitHexBX => raw_span_len.saturating_sub(4).saturating_mul(4),
        _ => raw_span_len.saturating_sub(3),
    };
    let bit_count = if (min_bits..=max_bits).contains(&est_bits) {
        est_bits
    } else {
        max_bits
    };
    let pad = max_bits.saturating_sub(bit_count);
    let mut out = Vec::with_capacity(bit_count);
    for idx in 0..bit_count {
        let pos = pad + idx;
        let b = bytes.get(pos / 8).copied().unwrap_or(0);
        let shift = 7 - (pos % 8);
        out.push(b'0' + ((b >> shift) & 1));
    }
    out
}

/// Packs left-to-right `'0'`/`'1'` ASCII bit characters into right-justified big-endian `HirType::Bit` storage bytes.
///
/// # Arguments
///
/// * `bits` - `'0'`/`'1'` ASCII bit slice (`len == bit_len`).
#[must_use]
pub(crate) fn pack_bit_chars_to_bytes(bits: &[u8]) -> Vec<u8> {
    let byte_len = bits.len().div_ceil(8).max(1);
    let pad = (byte_len * 8).saturating_sub(bits.len());
    let mut out = vec![0_u8; byte_len];
    for (idx, &ch) in bits.iter().enumerate() {
        if ch == b'1' {
            let pos = pad + idx;
            for slot in out.iter_mut().skip(pos / 8).take(1) {
                *slot |= 1_u8 << (7 - (pos % 8));
            }
        }
    }
    out
}

/// Promotes `HirType::Bit` places and `ZERO`/`0` comparands to [`coblang_hir::HirM20Expr::Bit`] when either side of a relation is a bit-string.
///
/// # Arguments
///
/// * `lhs` - Lowered subject [`HirExpr`].
/// * `rhs` - Lowered object [`HirExpr`].
/// * `span` - Relation span.
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
pub(crate) fn normalize_bit_relation_operands(
    lhs: &HirExpr,
    rhs: HirExpr,
    span: SourceSpan,
    interner: &SymbolInterner,
) -> (HirExpr, HirExpr) {
    let is_bit_hir = |e: &HirExpr| match e {
        HirExpr::M20(m) => matches!(m.as_ref(), coblang_hir::HirM20Expr::Bit(_)),
        HirExpr::Place(pl) => matches!(pl.effective_ty, coblang_hir::HirType::Bit { .. }),
        _ => false,
    };
    if !is_bit_hir(lhs) && !is_bit_hir(&rhs) {
        return (lhs.clone(), rhs);
    }
    if let (Some(lb), Some(rb)) = (
        coerce_to_hir_bit_expr(lhs.clone(), span, interner),
        coerce_to_hir_bit_expr(rhs.clone(), span, interner),
    ) {
        return (
            HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(lb)))),
            HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(rb)))),
        );
    }
    (lhs.clone(), rhs)
}

/// Checks without emitting diagnostics if `dref` resolves to a `78` / `01 CONSTANT`.
///
/// # Arguments
///
/// * `dref` - Candidate data reference.
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn lookup_constant_silent(
    dref: &DataRef,
    ctx: &UnitLowerCtx<'_>,
) -> Option<ResolvedSymbol> {
    if !dref.name.qualifiers.is_empty() || !dref.subscripts.is_empty() || dref.refmod.is_some() {
        return None;
    }
    let mut cur = Some(ctx.scope);
    while let Some(sc) = cur.and_then(|s| ctx.symtab.scope(s)) {
        if let Some(cand) = sc
            .by_name
            .get(&dref.name.base)
            .and_then(|list| list.first())
            && matches!(cand.target, ResolvedSymbol::Constant(_))
        {
            return Some(cand.target.clone());
        }
        cur = sc.parent_scope;
    }
    None
}

/// Checks without emitting diagnostics if `dref` resolves to a level-`88` or switch condition-name.
///
/// # Arguments
///
/// * `dref` - Candidate reference.
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn is_condition_symbol_silent(dref: &DataRef, ctx: &UnitLowerCtx<'_>) -> bool {
    let mut cur = Some(ctx.scope);
    while let Some(sc) = cur.and_then(|s| ctx.symtab.scope(s)) {
        if let Some(list) = sc.by_name.get(&dref.name.base)
            && list.iter().any(|c| {
                matches!(
                    c.target,
                    ResolvedSymbol::Condition88(_) | ResolvedSymbol::SwitchCondition { .. }
                )
            })
        {
            return true;
        }
        cur = sc.parent_scope;
    }
    false
}

/// Lowers `EventHandlers` (`ON EXCEPTION`, `AT END`, `INVALID KEY`, `ON OVERFLOW`).
///
/// # Arguments
///
/// * `eh` - AST event handlers.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_event_handlers(
    eh: &EventHandlers,
    ctx: &mut UnitLowerCtx<'_>,
) -> (Vec<HirStmt>, Vec<HirStmt>) {
    let mut a = Vec::new();
    let mut b = Vec::new();
    lower_stmt_slice(&eh.on_event, &mut a, ctx);
    if let Some(first) = eh.on_event.first()
        && a.is_empty()
    {
        a.push(HirStmt::Sentence {
            body: Vec::new(),
            span: first.span(),
        });
    }
    lower_stmt_slice(&eh.not_on_event, &mut b, ctx);
    if let Some(first) = eh.not_on_event.first()
        && b.is_empty()
    {
        b.push(HirStmt::Sentence {
            body: Vec::new(),
            span: first.span(),
        });
    }
    (a, b)
}

/// Applies `NegationMode` (`NOT`) to `cond`.
///
/// # Arguments
///
/// * `cond` - Base condition.
/// * `polarity` - `Positive` vs `Negated`.
#[must_use]
pub(crate) fn apply_polarity(cond: HirCondition, polarity: NegationMode) -> HirCondition {
    match polarity {
        NegationMode::Positive => cond,
        NegationMode::Negated => HirCondition::Not(Box::new(cond)),
    }
}
