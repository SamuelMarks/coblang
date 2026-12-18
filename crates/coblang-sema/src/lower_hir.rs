//! AST-to-HIR lowering pass (desugaring `CORRESPONDING`, `88` conditions, abbreviated relations, and `78` constants).

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    CoblangError, DataItemId, ProcedureId, ProgramUnitId, ReportId, Result, ScaleFactor, ScopeId,
    SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, OdoSlidePolicy, PerformReturnStyle,
    SymbolInterner, WarningGroup,
};
use coblang_hir::{
    DataCategory, ExceptionCheckMask, HirAdvancing, HirAlphabetTable, HirBinOp, HirCondition,
    HirConstValue, HirDataItem, HirDecimalSign, HirDisplayDevice, HirEnvTargetKind, HirExpr,
    HirFigurative, HirFileConnector, HirFlowExitKind, HirFunction, HirInitFiller, HirInitValueMode,
    HirInitialState, HirModule, HirOdoSlideMode, HirParagraph, HirPerformStyle, HirPlace,
    HirProcKind, HirProgram, HirProgramFormatting, HirRecursivity, HirRefMod, HirRelOp,
    HirReturnMode, HirRounding, HirStmt, HirSwitchSpec, HirTruthValue, ResolvedHirModule,
};
use coblang_syntax::ast::{
    AbbrevLogicOp, AbbrevRhs, BinaryOp, CallArg, ClassCheckKind, CommonVisibility,
    CompilationGroup, CompilationUnit, Condition, CorrespondingMode, DataDivision, DataRef,
    DataRefModifier, DecimalPointKind, DeviceMnemonicDecl, DisplayAdvancing, DivideOrientation,
    EnvironmentDivision, EventHandlers, ExitKind, Expr, FigurativeValue, GlobalVisibility,
    InitialState, InitializeFillerMode, InitializeValueMode, NegationMode, PerformControl,
    ProcedureDivision, ProgramAttributes, ProgramUnit, QualifiedName, Recursivity, RelOp,
    RoundedTarget, RoundingSpec, SignCheckKind, SizeErrorHandlers, Stmt, StopKind, SubscriptItem,
    TruthValue, UnaryOp, ValueAtom,
};

use crate::layout::{DataLayoutEnv, SolvedDataLayout, solve_data_division_with_preload};
use crate::m8_flow::{
    build_parent_place_with_subscripts, emit_flow_exit, emit_perform_control_loop,
    lower_alter_stmt, lower_evaluate_stmt, lower_sentence_list, lower_set_actions,
    resolve_perform_proc_bounds,
};
use crate::picture::PictureContext;
use crate::symbols::{ProcedureEntry, ResolvedSymbol, SymbolCandidate, SymbolTable};
use crate::typecheck::{
    DialectMoveCheckReq, EditedTargetPolicy, ElementaryRefModPolicy, ItemLengthBounds,
    MoveOverlapOperands, RefModCheckOptions, SubscriptArityPolicy, check_move_storage_overlap,
    eval_static_condition, validate_arith_category, validate_place_subscripts_and_refmod,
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

impl BuiltinSymbols {
    /// Interns all required builtin names once into `interner`.
    ///
    /// # Arguments
    ///
    /// * `interner` - Mutable [`SymbolInterner`].
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `intern` or a downstream fallible operation fails.
    fn new(interner: &mut SymbolInterner) -> Result<Self> {
        let mut by_name = BTreeMap::new();
        let mut zero = SymbolId::new(0);
        for &name in BUILTIN_SYMBOL_NAMES {
            let sym = interner.intern(name)?;
            if name == "0" {
                zero = sym;
            }
            by_name.insert(name, sym);
        }
        Ok(Self { zero, by_name })
    }

    /// Looks up a pre-interned [`SymbolId`] by static canonical key.
    ///
    /// # Arguments
    ///
    /// * `name` - Static canonical symbol key from [`BUILTIN_SYMBOL_NAMES`].
    #[must_use]
    fn get(&self, name: &'static str) -> SymbolId {
        self.by_name.get(name).copied().unwrap_or(self.zero)
    }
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

/// Runs semantic analysis and lowers a [`CompilationGroup`] into a [`ResolvedHirModule`].
///
/// # Arguments
///
/// * `raw_group` - Parsed AST compilation group.
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Diagnostic sink.
///
/// # Errors
///
/// Returns [`CoblangError::SemanticError`] if any lexical, syntactic, or semantic hard errors were recorded in `sink`.
pub fn lower_compilation_group(
    raw_group: &CompilationGroup,
    dialect: &DialectConfig,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<ResolvedHirModule> {
    let expanded_group = if crate::m20_xml_json_oo::oo_supported_in_dialect(dialect) {
        crate::oo_iso2002::preprocess_oo_compilation_group(raw_group, interner, sink)?
    } else {
        raw_group.clone()
    };
    let group = &expanded_group;
    let builtins = BuiltinSymbols::new(interner)?;
    validate_group_prototypes(group, dialect, interner, sink);
    crate::symbols::validate_program_group_definitions(group, dialect, interner, sink);
    let oo_catalog = crate::m20_xml_json_oo::OoGroupCatalog::build(group, dialect, interner, sink);
    let udf_sigs = crate::intrinsics::collect_group_udf_signatures(group, dialect, interner, sink)
        .unwrap_or_default();
    let mut prog_keys = BTreeSet::new();
    let mut prog_strong_sigs = BTreeMap::new();
    let mut global_strong = BTreeSet::new();
    for unit in &group.units {
        if let CompilationUnit::Program(pr) = unit {
            collect_program_tree_strong_sigs(
                pr,
                &mut global_strong,
                &mut prog_keys,
                &mut prog_strong_sigs,
                interner,
            );
        }
    }
    let mut env = GroupLowerEnv {
        next_unit_id: 0,
        dialect,
        turn_directives: &group.turn_directives,
        dpc_directives: &group.dpc_in_data_directives,
        oo_catalog,
        active_oo_repo: None,
        active_oo_method: None,
        udf_sigs,
        prog_keys,
        prog_strong_sigs,
        unit_role: ActiveUnitRole::ProgramOrMethod,
        ec_decl_by_unit: BTreeMap::new(),
        report_cat_by_unit: BTreeMap::new(),
        m13_units: Vec::new(),
        symtab: SymbolTable::default(),
        builtins,
        interner,
        sink,
    };
    let mut module = HirModule {
        pointer_width: dialect.pointer_width,
        target_endianness: dialect.target_arch.endianness(),
        ..HirModule::default()
    };

    for unit in &group.units {
        lower_top_unit(unit, &mut module, &mut env)?;
    }
    module.m13_units = env.m13_units;

    if env.sink.has_errors() {
        let first_message = env
            .sink
            .diagnostics()
            .iter()
            .find(|d| d.severity == coblang_common::DiagnosticSeverity::Error)
            .map_or_else(String::new, |d| d.message.clone());
        return Err(CoblangError::SemanticError {
            diagnostic_count: env.sink.error_count(),
            first_message,
        });
    }

    Ok(ResolvedHirModule(module))
}

/// Recursively collects uppercase program keys and `(param_strong_types, return_strong_type)` signatures across `pr` and its nested subprograms.
///
/// # Arguments
///
/// * `pr` - AST [`ProgramUnit`].
/// * `inherited_strong` - Mutable set of `STRONG` `TYPEDEF` canonical names visible from enclosing scopes.
/// * `prog_keys` - Output set of uppercase external program names.
/// * `prog_strong_sigs` - Output map from uppercase external program name to formal `STRONG` signature.
/// * `interner` - Shared [`SymbolInterner`].
fn collect_program_tree_strong_sigs(
    pr: &ProgramUnit,
    inherited_strong: &mut BTreeSet<String>,
    prog_keys: &mut BTreeSet<String>,
    prog_strong_sigs: &mut BTreeMap<String, (Vec<Option<String>>, Option<String>)>,
    interner: &SymbolInterner,
) {
    let pid = &pr.identification.program_id;
    let key = pid.external_alias.map_or_else(
        || {
            interner
                .resolve_canonical(pid.name)
                .unwrap_or("")
                .to_owned()
        },
        |al| {
            interner
                .resolve_original(al)
                .unwrap_or("")
                .to_ascii_uppercase()
        },
    );
    let _ignored = prog_keys.insert(key.clone());
    let local_strong = crate::typecheck::collect_data_division_strong_typedefs(
        &pr.data,
        inherited_strong,
        interner,
    );
    let sig = crate::typecheck::collect_unit_formal_strong_sig(
        &pr.data,
        &pr.procedure.header,
        &local_strong,
        interner,
    );
    let _ignored = prog_strong_sigs.insert(key, sig);
    *inherited_strong = local_strong;
    for child in &pr.nested_programs {
        collect_program_tree_strong_sigs(
            child,
            inherited_strong,
            prog_keys,
            prog_strong_sigs,
            interner,
        );
    }
}

/// Validates top-level prototype ordering and prototype-vs-definition signature matching (`syn_misc/0080`).
///
/// # Arguments
///
/// * `group` - Parsed [`CompilationGroup`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
fn validate_group_prototypes(
    group: &CompilationGroup,
    dialect: &DialectConfig,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let mut saw_concrete = false;
    let mut prototypes: BTreeMap<String, (ActiveUnitRole, String)> = BTreeMap::new();
    for unit in &group.units {
        match unit {
            CompilationUnit::Program(pr) => {
                let pid = &pr.identification.program_id;
                let (ext_key, ext_orig) =
                    resolve_unit_ext_key(pid.name, pid.external_alias, interner);
                let sig = build_unit_proto_sig_fingerprint(
                    &pr.environment,
                    &pr.data,
                    &pr.procedure,
                    dialect,
                    interner,
                );
                if pid.attributes.prototype == coblang_syntax::ast::PrototypeKind::Prototype {
                    if saw_concrete {
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0003Syntax,
                            Some(pid.span),
                            String::from(
                                "prototypes must come before any program/function definitions",
                            ),
                        ));
                    }
                    let _ignored =
                        prototypes.insert(ext_key, (ActiveUnitRole::ProgramOrMethod, sig));
                } else {
                    saw_concrete = true;
                    if let Some((proto_role, proto_sig)) = prototypes.get(&ext_key)
                        && (*proto_role != ActiveUnitRole::ProgramOrMethod || *proto_sig != sig)
                    {
                        let warn_sp = first_proc_stmt_span(&pr.procedure).or(pr.procedure.span);
                        sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            WarningGroup::CallParams,
                            warn_sp,
                            format!("prototype and definition of '{ext_orig}' do not match"),
                        ));
                    }
                }
            }
            CompilationUnit::Function(fu) => {
                let fid = &fu.function_id;
                let (ext_key, ext_orig) =
                    resolve_unit_ext_key(fid.name, fid.external_alias, interner);
                let sig = build_unit_proto_sig_fingerprint(
                    &fu.environment,
                    &fu.data,
                    &fu.procedure,
                    dialect,
                    interner,
                );
                if fid.prototype == coblang_syntax::ast::PrototypeKind::Prototype {
                    if saw_concrete {
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0003Syntax,
                            Some(fid.span),
                            String::from(
                                "prototypes must come before any program/function definitions",
                            ),
                        ));
                    }
                    let _ignored = prototypes.insert(ext_key, (ActiveUnitRole::FunctionUnit, sig));
                } else {
                    saw_concrete = true;
                    if let Some((proto_role, proto_sig)) = prototypes.get(&ext_key)
                        && (*proto_role != ActiveUnitRole::FunctionUnit || *proto_sig != sig)
                    {
                        let warn_sp = first_proc_stmt_span(&fu.procedure).or(fu.procedure.span);
                        sink.emit(Diagnostic::warning(
                            DiagnosticCode::W0006GeneralWarning,
                            WarningGroup::CallParams,
                            warn_sp,
                            format!("prototype and definition of '{ext_orig}' do not match"),
                        ));
                    }
                }
            }
            CompilationUnit::Class(_) | CompilationUnit::Interface(_) => {}
        }
    }
}

/// Resolves `(uppercase_ext_key, original_ext_name)` for a `PROGRAM-ID` or `FUNCTION-ID` header.
///
/// # Arguments
///
/// * `name` - Internal unit name symbol.
/// * `alias` - Optional `AS "literal"` symbol.
/// * `interner` - Symbol interner.
#[must_use]
fn resolve_unit_ext_key(
    name: SymbolId,
    alias: Option<SymbolId>,
    interner: &SymbolInterner,
) -> (String, String) {
    alias.map_or_else(
        || {
            let orig = interner.resolve_original(name).unwrap_or("").to_owned();
            let canon = interner.resolve_canonical(name).unwrap_or("").to_owned();
            (canon, orig)
        },
        |al| {
            let orig = interner.resolve_original(al).unwrap_or("").to_owned();
            (orig.to_ascii_uppercase(), orig)
        },
    )
}

/// Computes a deterministic signature fingerprint of `USING` and `RETURNING` linkage items for prototype matching.
///
/// # Arguments
///
/// * `env` - Unit `ENVIRONMENT DIVISION`.
/// * `data` - Unit `DATA DIVISION`.
/// * `proc_div` - Unit `PROCEDURE DIVISION`.
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Mutable [`SymbolInterner`].
fn build_unit_proto_sig_fingerprint(
    env: &EnvironmentDivision,
    data: &DataDivision,
    proc_div: &ProcedureDivision,
    dialect: &DialectConfig,
    interner: &mut SymbolInterner,
) -> String {
    use core::fmt::Write as _;
    let mut tmp_symtab = SymbolTable::default();
    let sc = tmp_symtab.create_scope(None);
    let mut dummy_sink = DiagnosticSink::new(coblang_diag::WarningPolicy::default(), 64);
    let pic_ctx = extract_picture_context(env, interner);
    let layout = solve_data_division_with_preload(
        SolvedDataLayout::default(),
        data,
        sc,
        pic_ctx,
        DataLayoutEnv {
            dialect,
            symtab: &mut tmp_symtab,
            interner,
            sink: &mut dummy_sink,
        },
    )
    .unwrap_or_default();
    let fmt_sym = |sym: SymbolId| -> String {
        let Some(it) = tmp_symtab
            .resolve_symbol_silent(sc, sym, &[])
            .and_then(|rs| match rs {
                ResolvedSymbol::DataItem(did) => layout.items.get(did.as_u32() as usize),
                _ => None,
            })
        else {
            return String::from("?");
        };
        let mut s = format!("{:?}:{}", it.ty, it.total_byte_size);
        for ch in it
            .children
            .iter()
            .filter_map(|&cid| layout.items.get(cid.as_u32() as usize))
        {
            let _ignored = write!(s, ";{:?}:{}", ch.ty, ch.total_byte_size);
        }
        s
    };
    let params: Vec<String> = proc_div
        .header
        .using_params
        .iter()
        .map(|p| format!("{:?}:{:?}:{}", p.mode, p.optionality, fmt_sym(p.name)))
        .collect();
    let ret_s = proc_div
        .header
        .returning
        .map_or_else(|| String::from("NONE"), fmt_sym);
    format!("U=[{}]|R={ret_s}", params.join(","))
}

/// Returns the [`SourceSpan`] of the first statement in `proc_div`, if any.
///
/// # Arguments
///
/// * `proc_div` - Parsed [`ProcedureDivision`].
#[must_use]
fn first_proc_stmt_span(proc_div: &ProcedureDivision) -> Option<SourceSpan> {
    if let Some(st) = proc_div
        .initial_sentences
        .iter()
        .flat_map(|s| &s.statements)
        .next()
    {
        return Some(st.span());
    }
    if let Some(st) = proc_div
        .paragraphs
        .iter()
        .flat_map(|p| &p.sentences)
        .flat_map(|s| &s.statements)
        .next()
    {
        return Some(st.span());
    }
    proc_div
        .sections
        .iter()
        .flat_map(|sec| {
            sec.initial_sentences
                .iter()
                .chain(sec.paragraphs.iter().flat_map(|p| &p.sentences))
        })
        .flat_map(|s| &s.statements)
        .next()
        .map(Stmt::span)
}

/// Lowers one top-level [`CompilationUnit`] into `module`.
///
/// # Arguments
///
/// * `unit` - Top-level AST compilation unit.
/// * `module` - Output [`HirModule`].
/// * `env` - Group lowering environment.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_program_tree_into`, `lower_unit_parts` or a downstream fallible operation fails.
fn lower_top_unit(
    unit: &CompilationUnit,
    module: &mut HirModule,
    env: &mut GroupLowerEnv<'_>,
) -> Result<()> {
    match unit {
        CompilationUnit::Program(prog) => {
            if prog.identification.program_id.attributes.prototype
                == coblang_syntax::ast::PrototypeKind::Concrete
            {
                lower_program_tree_into(prog, module, env)?;
            } else {
                let parts = UnitAstSlice {
                    name: prog.identification.program_id.name,
                    attrs: prog.identification.program_id.attributes,
                    default_rounded: prog.identification.options.default_rounded,
                    arithmetic_mode: prog.identification.options.arithmetic,
                    env: &prog.environment,
                    data: &prog.data,
                    proc_div: &prog.procedure,
                    span: prog.span,
                };
                let _ignored = lower_unit_parts(&parts, None, env)?;
            }
        }
        CompilationUnit::Function(func) => {
            let parts = UnitAstSlice {
                name: func.function_id.name,
                attrs: ProgramAttributes {
                    common: CommonVisibility::PrivateToParent,
                    initial: InitialState::Resident,
                    recursive: Recursivity::Recursive,
                    prototype: func.function_id.prototype,
                },
                default_rounded: None,
                arithmetic_mode: None,
                env: &func.environment,
                data: &func.data,
                proc_div: &func.procedure,
                span: func.span,
            };
            let ext_name = func
                .function_id
                .external_alias
                .unwrap_or(func.function_id.name);
            env.unit_role = ActiveUnitRole::FunctionUnit;
            let body_res = lower_unit_parts(&parts, None, env);
            env.unit_role = ActiveUnitRole::ProgramOrMethod;
            let body = body_res?;
            if func.function_id.prototype == coblang_syntax::ast::PrototypeKind::Concrete {
                module.functions.push(HirFunction {
                    name: func.function_id.name,
                    external_name: ext_name,
                    body,
                });
            }
        }
        CompilationUnit::Class(cls) => {
            crate::m20_xml_json_oo::lower_class_unit(cls, module, env)?;
        }
        CompilationUnit::Interface(iface) => {
            crate::m20_xml_json_oo::lower_interface_unit(iface, module, env)?;
        }
    }
    Ok(())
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

/// Iteratively lowers a root `ProgramUnit` and all nested subprograms into `module.programs`.
///
/// # Arguments
///
/// * `root` - Top-level AST program unit.
/// * `module` - Output [`HirModule`].
/// * `env` - Group lowering environment.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_unit_parts` or a downstream fallible operation fails.
fn lower_program_tree_into(
    root: &ProgramUnit,
    module: &mut HirModule,
    env: &mut GroupLowerEnv<'_>,
) -> Result<()> {
    let mut stack: Vec<ProgramTreeFrame<'_>> = vec![ProgramTreeFrame {
        unit: root,
        parent_info: None,
        inherited_cfg: None,
    }];
    let mut nodes: Vec<(HirProgram, Option<usize>)> = Vec::new();

    while let Some(frame) = stack.pop() {
        let cur = frame.unit;
        let parent_info = frame.parent_info;
        let inherited_cfg = frame.inherited_cfg;
        let parent_hir = parent_info.and_then(|(pi, _)| nodes.get(pi).map(|(h, _)| h));
        let is_common = cur.identification.program_id.attributes.common == CommonVisibility::Common;
        let synthesized_env = if cur.environment.span.is_none() {
            inherited_cfg.map(|cfg| {
                let mut cloned_cfg = cfg.clone();
                cloned_cfg.special_names.crt_status = None;
                cloned_cfg.special_names.cursor = None;
                EnvironmentDivision {
                    configuration: cloned_cfg,
                    input_output: cur.environment.input_output.clone(),
                    span: None,
                }
            })
        } else {
            None
        };
        let eff_env = synthesized_env.as_ref().unwrap_or(&cur.environment);
        let next_cfg = if cur.environment.span.is_some() {
            Some(&cur.environment.configuration)
        } else {
            inherited_cfg
        };
        let parts = UnitAstSlice {
            name: cur.identification.program_id.name,
            attrs: cur.identification.program_id.attributes,
            default_rounded: cur.identification.options.default_rounded,
            arithmetic_mode: cur.identification.options.arithmetic,
            env: eff_env,
            data: &cur.data,
            proc_div: &cur.procedure,
            span: cur.span,
        };
        let hir = lower_unit_parts(&parts, parent_hir, env)?;
        let my_scope = hir.scope;
        if let Some((_, p_scope)) = parent_info {
            let child_name = hir.name;
            env.symtab.scope_mut(p_scope).into_iter().for_each(|sc| {
                sc.child_programs.push((child_name, my_scope, is_common));
            });
        }
        let my_idx = nodes.len();
        nodes.push((hir, parent_info.map(|(pi, _)| pi)));
        for child in cur.nested_programs.iter().rev() {
            stack.push(ProgramTreeFrame {
                unit: child,
                parent_info: Some((my_idx, my_scope)),
                inherited_cfg: next_cfg,
            });
        }
    }

    let mut attached: BTreeMap<usize, Vec<HirProgram>> = BTreeMap::new();
    for (idx, (mut hir, parent_idx)) in nodes.into_iter().enumerate().rev() {
        if let Some(mut kids) = attached.remove(&idx) {
            kids.reverse();
            hir.nested = kids;
        }
        if let Some(pi) = parent_idx {
            attached.entry(pi).or_default().push(hir);
        } else {
            module.programs.push(hir);
        }
    }
    Ok(())
}

/// Core unit lowerer shared across `PROGRAM-ID`, `FUNCTION-ID`, and `METHOD-ID`.
///
/// Creates the lexical [`ScopeId`] and preloaded `IS GLOBAL` [`SolvedDataLayout`] for a unit.
///
/// # Arguments
///
/// * `parent_hir` - Optional enclosing parent [`HirProgram`].
/// * `symtab` - Shared [`SymbolTable`].
fn create_unit_scope_and_preload(
    parent_hir: Option<&HirProgram>,
    symtab: &mut SymbolTable,
) -> (ScopeId, SolvedDataLayout) {
    let (scope, mut preloaded) = if let Some(p_hir) = parent_hir {
        let (inh_scope, pre) =
            crate::m11_pointers::prepare_inherited_global_context(p_hir, p_hir.scope, symtab);
        (symtab.create_scope(Some(inh_scope)), pre)
    } else {
        (symtab.create_scope(None), SolvedDataLayout::default())
    };
    for it in &mut preloaded.items {
        it.scope = scope;
    }
    (scope, preloaded)
}

/// Tuple bundling solved `SPECIAL-NAMES`, `PictureContext`, data layout, and file connectors.
type SolvedUnitDataAndFiles = (
    crate::special_names_hir::LoweredSpecialNames,
    PictureContext,
    SolvedDataLayout,
    Vec<HirFileConnector>,
);

/// Solves `SPECIAL-NAMES`, `DATA DIVISION` layout, and `FILE-CONTROL` connectors for a unit.
///
/// # Arguments
///
/// * `parts` - [`UnitAstSlice`] containing divisions.
/// * `unit_id` - Program unit identifier.
/// * `scope` - Unit lexical [`ScopeId`].
/// * `preloaded` - Inherited `IS GLOBAL` [`SolvedDataLayout`].
/// * `env` - Group lowering environment.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or layout resolution fails.
fn solve_unit_data_and_files(
    parts: &UnitAstSlice<'_>,
    unit_id: ProgramUnitId,
    scope: ScopeId,
    preloaded: SolvedDataLayout,
    env: &mut GroupLowerEnv<'_>,
) -> Result<SolvedUnitDataAndFiles> {
    let sn_tables = crate::special_names_hir::build_special_names_tables_with_dialect(
        parts.env,
        env.dialect,
        env.interner,
    );
    register_special_names(
        parts.env,
        &sn_tables.alphabets,
        &sn_tables.switches,
        scope,
        &mut env.symtab,
        env.dialect,
        env.interner,
    );
    let pic_ctx = extract_picture_context(parts.env, env.interner);
    if sn_tables.collating_sequence.is_some() {
        let fmt = crate::m17_charset::build_m17_program_formatting(pic_ctx, env.dialect);
        let ext = crate::m17_charset::resolve_program_collating_extremes(
            sn_tables.collating_sequence,
            &sn_tables.alphabets,
            fmt,
        );
        env.symtab
            .scope_mut(scope)
            .into_iter()
            .for_each(|sc| sc.collating_extremes = Some(ext));
    }
    let odoslide_dialect_storage = build_odoslide_override_dialect(parts.span.file_id, env);
    let eff_dialect = odoslide_dialect_storage.as_ref().unwrap_or(env.dialect);
    let layout_res = solve_data_division_with_preload(
        preloaded,
        parts.data,
        scope,
        pic_ctx,
        DataLayoutEnv {
            dialect: eff_dialect,
            symtab: &mut env.symtab,
            interner: env.interner,
            sink: env.sink,
        },
    );
    let mut layout = layout_res?;
    apply_post_layout_unit_hooks(parts, unit_id, scope, eff_dialect, &mut layout, env)?;
    crate::special_names_hir::validate_special_names_division(
        parts.env,
        &layout.items,
        &layout.special_names_role_items,
        crate::special_names_hir::SpecialNamesCheckEnv {
            scope,
            symtab: &env.symtab,
            dialect: eff_dialect,
            interner: env.interner,
        },
        env.sink,
    );
    crate::m14_fileio::synthesize_implicit_file_vars(
        crate::m14_fileio::ImplicitFileVarUnit {
            env_div: parts.env,
            data_div: parts.data,
            proc_div_span: parts.proc_div.span,
            scope,
        },
        eff_dialect,
        &mut layout.items,
        &mut env.symtab,
        env.interner,
        env.sink,
    );
    let mut items_for_same = layout.items.clone();
    let files = {
        let fenv = crate::m14_fileio::FileResolveEnv {
            unit_id,
            scope,
            layout: &layout,
            dialect: env.dialect,
            alphabets: &sn_tables.alphabets,
            prog_collating_seq: sn_tables.collating_sequence,
            symtab: &env.symtab,
            interner: env.interner,
        };
        crate::m14_fileio::resolve_unit_file_connectors(
            parts.env,
            parts.data,
            &fenv,
            &mut items_for_same,
            env.sink,
        )
    };
    layout.items = items_for_same;
    Ok((sn_tables, pic_ctx, layout, files))
}

/// Clones `env.dialect` with `ODOSLIDE` enabled when an active `>>TURN ODOSLIDE CHECKING ON` directive covers `file_id`.
///
/// # Arguments
///
/// * `file_id` - Source [`coblang_common::FileId`] of the unit.
/// * `env` - Group lowering environment.
fn build_odoslide_override_dialect(
    file_id: coblang_common::FileId,
    env: &GroupLowerEnv<'_>,
) -> Option<DialectConfig> {
    env.turn_directives
        .iter()
        .any(|d| {
            d.span.file_id == file_id
                && d.state == coblang_pp::TurnCheckingState::Enabled
                && d.exception_names.iter().any(|n| n == "ODOSLIDE")
        })
        .then(|| {
            let mut d = env.dialect.clone();
            d.odo_slide = OdoSlidePolicy::SlideVariablyLocated;
            d.complex_odo = coblang_diag::OdoComplexity::ComplexAllowed;
            d
        })
}

/// Applies conditional `DEBUG-ITEM` eviction, executable main `USING` validation, and `-farithmetic-osvs` tagging.
///
/// # Arguments
///
/// * `parts` - Unit AST divisions.
/// * `unit_id` - Program unit identifier.
/// * `scope` - Unit lexical scope.
/// * `eff_dialect` - Effective dialect configuration for this unit.
/// * `layout` - Solved Data Division layout.
/// * `env` - Group lowering environment.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if interning the OSVS marker symbol fails.
fn apply_post_layout_unit_hooks(
    parts: &UnitAstSlice<'_>,
    unit_id: ProgramUnitId,
    scope: ScopeId,
    eff_dialect: &DialectConfig,
    layout: &mut SolvedDataLayout,
    env: &mut GroupLowerEnv<'_>,
) -> Result<()> {
    let has_debug_mode =
        parts.env.configuration.debugging_mode == coblang_syntax::ast::DebuggingMode::Enabled;
    let has_use_for_debugging = parts.proc_div.declaratives.iter().any(|d| {
        matches!(
            d.use_clause,
            coblang_syntax::ast::UseClause::ForDebugging { .. }
        )
    });
    if !has_debug_mode
        && !has_use_for_debugging
        && !eff_dialect
            .driver_flags
            .contains(coblang_diag::DriverDialectFlag::GcobolFlavor)
    {
        env.symtab
            .evict_synthesized_debug_item_group(scope, &layout.items, env.interner);
    }
    if unit_id == ProgramUnitId::new(0)
        && env.unit_role != ActiveUnitRole::FunctionUnit
        && eff_dialect
            .driver_flags
            .contains(coblang_diag::DriverDialectFlag::ExecutableMain)
    {
        crate::symbols::validate_main_program_using_params(
            crate::symbols::ProgramEntryRole::ExecutableMain,
            parts.proc_div,
            scope,
            &env.symtab,
            &layout.items,
            env.interner,
            env.sink,
        );
    }
    if is_arithmetic_osvs(eff_dialect) {
        let osvs_sym = env.interner.intern("__COBLANG_ARITH_OSVS")?;
        push_unit_marker_item(&mut layout.items, scope, osvs_sym, parts.span);
    }
    if eff_dialect.fast_compare_policy == coblang_diag::FastComparePolicy::Disabled {
        let nfc_sym = env.interner.intern("__COBLANG_NO_FAST_COMPARE")?;
        push_unit_marker_item(&mut layout.items, scope, nfc_sym, parts.span);
    }
    if eff_dialect.bounds_checks.subscript == coblang_diag::BoundCheckToggle::EnabledFatal
        && eff_dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::EcDataIncompatible)
            != Some(&coblang_diag::FeatureDisposition::Ignore)
        && matches!(
            eff_dialect.base_dialect,
            coblang_common::Dialect::Gnu | coblang_common::Dialect::Default
        )
    {
        let dbg_num_sym = env.interner.intern("__COBLANG_GNU_DEBUG_NUMERIC")?;
        push_unit_marker_item(&mut layout.items, scope, dbg_num_sym, parts.span);
    }
    if eff_dialect.ref_mod_group_bounds() {
        let rmgb_sym = env.interner.intern("__COBLANG_REFMOD_GROUP_BOUNDS")?;
        push_unit_marker_item(&mut layout.items, scope, rmgb_sym, parts.span);
    }
    Ok(())
}

/// Appends a 1-byte synthetic `WorkingStorage` marker [`HirDataItem`] to `items`.
///
/// # Arguments
///
/// * `items` - Unit `HirDataItem` vector.
/// * `scope` - Owning [`coblang_common::ScopeId`].
/// * `sym` - Interned `__COBLANG_*` marker symbol.
/// * `span` - Unit header [`coblang_common::SourceSpan`].
fn push_unit_marker_item(
    items: &mut Vec<HirDataItem>,
    scope: ScopeId,
    sym: SymbolId,
    span: SourceSpan,
) {
    let marker_id = DataItemId::new(u32::try_from(items.len()).unwrap_or(0));
    items.push(HirDataItem {
        id: marker_id,
        scope,
        name: Some(sym),
        level: coblang_common::LevelNumber::Independent77,
        parent: None,
        children: Vec::new(),
        section: coblang_hir::HirStorageSection::WorkingStorage,
        ty: coblang_hir::HirType::Alphanumeric {
            byte_len: 1,
            justified: coblang_hir::JustifiedSpec::Left,
        },
        byte_offset: coblang_common::ByteOffset::ZERO,
        total_byte_size: 1,
        dimensions: Vec::new(),
        redefines: None,
        strong_typedef: None,
        initial_value: None,
        span,
    });
}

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

/// Builds the unit [`crate::intrinsics::UnitRepositoryScope`] for `parts`.
///
/// # Arguments
///
/// * `parts` - Unit AST divisions.
/// * `env` - Group lowering environment.
fn build_unit_repo_scope_for_parts(
    parts: &UnitAstSlice<'_>,
    env: &mut GroupLowerEnv<'_>,
) -> crate::intrinsics::UnitRepositoryScope {
    let is_function_unit = env.unit_role == ActiveUnitRole::FunctionUnit;
    crate::intrinsics::build_unit_repository_scope(
        &parts.env.configuration.repository,
        crate::intrinsics::RepositoryBuildEnv {
            current_unit_name: parts.name,
            is_function_unit,
            special_names: &parts.env.configuration.special_names,
            udf_sigs: &env.udf_sigs,
            prog_keys: &env.prog_keys,
            dialect: env.dialect,
        },
        env.interner,
        env.sink,
    )
    .unwrap_or_default()
}

/// Counts non-declarative paragraphs and section headers in `proc_div`.
///
/// # Arguments
///
/// * `proc_div` - Unit [`ProcedureDivision`].
#[must_use]
fn count_normal_procedures(proc_div: &ProcedureDivision) -> u32 {
    u32::try_from(
        proc_div.paragraphs.len()
            + proc_div
                .sections
                .iter()
                .map(|s| 1 + s.paragraphs.len())
                .sum::<usize>(),
    )
    .unwrap_or(0)
}

/// Tuple bundling unit body output artifacts (`report_plans`, `screen_plans`, `screen_special_regs`, `entry_statements`, `procedures`).
type LoweredUnitBodyArtifacts = (
    Vec<coblang_hir::HirReportPlan>,
    Vec<coblang_hir::HirScreenPlan>,
    coblang_hir::HirScreenSpecialRegs,
    Vec<HirStmt>,
    Vec<HirParagraph>,
);

/// Lowers `REPORT`, `SCREEN`, `M13` exception rules, and `PROCEDURE DIVISION` inside [`UnitLowerCtx`].
///
/// # Arguments
///
/// * `parts` - Unit AST divisions.
/// * `parent_hir` - Optional enclosing parent program.
/// * `ids_and_pic` - `(unit_id, scope, normal_proc_cnt, pic_ctx)` tuple.
/// * `data_and_procs` - Mutable layout/files plus declaratives and section bounds.
/// * `tables_and_repos` - `SPECIAL-NAMES`, intrinsic repository, and OO repository bindings.
/// * `catalogs` - `(report_catalog, screen_catalog)` tuple.
/// * `env` - Group lowering environment.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `M13` exception rule interning fails.
fn lower_unit_body_with_ctx(
    parts: &UnitAstSlice<'_>,
    parent_hir: Option<&HirProgram>,
    ids_and_pic: (ProgramUnitId, ScopeId, u32, PictureContext),
    data_and_procs: (
        &mut SolvedDataLayout,
        &mut [HirFileConnector],
        &[coblang_hir::HirDeclarativeRule],
        &[ProcedureId],
    ),
    tables_and_repos: (
        &crate::special_names_hir::LoweredSpecialNames,
        &crate::intrinsics::UnitRepositoryScope,
        &crate::m20_xml_json_oo::OoRepoBindings,
    ),
    catalogs: (
        crate::m18_report::UnitReportCatalog,
        &crate::m19_screen::UnitScreenCatalog,
    ),
    env: &mut GroupLowerEnv<'_>,
) -> Result<LoweredUnitBodyArtifacts> {
    let (unit_id, scope, normal_proc_cnt, pic_ctx) = ids_and_pic;
    let (layout, files, declaratives, section_ends) = data_and_procs;
    let (sn_tables, repo_scope, unit_oo_repo) = tables_and_repos;
    let (report_catalog, screen_catalog) = catalogs;
    let unit_orig_name = env
        .interner
        .resolve_original(parts.name)
        .unwrap_or("prog")
        .to_owned();
    let inherited_ec_decls = parent_hir
        .and_then(|p| env.ec_decl_by_unit.get(&p.id).cloned())
        .unwrap_or_default();
    let is_function_unit = env.unit_role == ActiveUnitRole::FunctionUnit;
    let default_rounding = parts
        .default_rounded
        .map_or(HirRounding::NearestAwayFromZero, |sym| {
            map_rounding(
                RoundingSpec::Rounded(Some(sym)),
                HirRounding::NearestAwayFromZero,
                env.interner,
            )
        });
    let ((r_plans, s_plans, s_regs, mut es, mut ps), spec, dplan) = {
        let mut lctx = UnitLowerCtx {
            scope,
            unit_name: parts.name,
            unit_orig_name,
            is_function_unit,
            default_rounding,
            layout,
            linkage_entries: &parts.data.linkage,
            files,
            declaratives,
            symtab: &env.symtab,
            builtins: &env.builtins,
            dialect: env.dialect,
            turn_directives: env.turn_directives,
            dpc_directives: env.dpc_directives,
            pic_ctx,
            decimal_point: pic_ctx.decimal_point,
            udf_sigs: &env.udf_sigs,
            prog_strong_sigs: &env.prog_strong_sigs,
            repo_scope,
            oo_catalog: &env.oo_catalog,
            oo_repo: unit_oo_repo,
            oo_method: env.active_oo_method.as_ref(),
            report_catalog: &report_catalog,
            screen_catalog,
            alphabets: &sn_tables.alphabets,
            prog_collating_seq: sn_tables.collating_sequence,
            switches: &sn_tables.switches,
            device_map: &parts.env.configuration.special_names.devices,
            xml_schemas: &parts.env.configuration.special_names.xml_schemas,
            multi_record_lock_files: collect_multi_record_lock_files(parts.env),
            section_ends,
            normal_proc_cnt,
            decl_region: crate::m13_exceptions::DeclarativeRegion::NormalBody,
            active_proc_label: String::new(),
            unit_turns: Vec::new(),
            turn_cursor: 0,
            stmt_ec_policy: StmtExceptionCheckPolicy::None,
            referenced_items: BTreeSet::new(),
            bound_items: BTreeSet::new(),
            interner: env.interner,
            sink: env.sink,
        };
        run_unit_lowering_pipeline(
            parts,
            unit_id,
            normal_proc_cnt,
            pic_ctx,
            &inherited_ec_decls,
            (&report_catalog, screen_catalog, env.turn_directives),
            &mut lctx,
        )?
    };
    crate::m13_exceptions::apply_nist_db_instrumentation(&mut es, &mut ps, normal_proc_cnt, &dplan);
    env.ec_decl_by_unit
        .insert(unit_id, spec.ec_declaratives.clone());
    env.report_cat_by_unit.insert(unit_id, report_catalog);
    env.m13_units.push(spec);
    Ok((r_plans, s_plans, s_regs, es, ps))
}

/// Runs report, screen, `M13` exception, and procedure-division HIR lowering over an initialized [`UnitLowerCtx`].
///
/// # Arguments
///
/// * `parts` - Parsed unit AST slice.
/// * `unit_id` - Current [`ProgramUnitId`].
/// * `normal_proc_cnt` - Number of non-declarative procedures.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `inherited_ec_decls` - Inherited `GLOBAL` `EC-*` declarative bindings from enclosing parents.
/// * `cats_and_turns` - `(report_catalog, screen_catalog, turn_directives)` tuple.
/// * `lctx` - Initialized [`UnitLowerCtx`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `M13` exception rule interning fails.
fn run_unit_lowering_pipeline(
    parts: &UnitAstSlice<'_>,
    unit_id: ProgramUnitId,
    normal_proc_cnt: u32,
    pic_ctx: PictureContext,
    inherited_ec_decls: &[coblang_hir::HirEcDeclarativeRule],
    cats_and_turns: (
        &crate::m18_report::UnitReportCatalog,
        &crate::m19_screen::UnitScreenCatalog,
        &[coblang_pp::TurnDirectiveRecord],
    ),
    lctx: &mut UnitLowerCtx<'_>,
) -> Result<(
    LoweredUnitBodyArtifacts,
    coblang_hir::HirM13UnitSpec,
    crate::m13_exceptions::UnitDebugInstrumentationPlan,
)> {
    let (report_catalog, screen_catalog, turn_directives) = cats_and_turns;
    let r_plans = crate::m18_report::lower_unit_report_plans(parts.data, report_catalog, lctx);
    let (s_plans, s_regs) = crate::m19_screen::lower_unit_screen_plans(
        parts.env,
        parts.data,
        pic_ctx,
        screen_catalog,
        lctx,
    );
    lctx.unit_turns =
        crate::m13_exceptions::collect_unit_turn_directives(turn_directives, parts.span, lctx);
    let (spec, dplan) = crate::m13_exceptions::build_m13_unit_rules(
        unit_id,
        parts.env.configuration.debugging_mode,
        parts.proc_div,
        normal_proc_cnt,
        inherited_ec_decls,
        lctx,
    )?;
    let raising_opt = crate::cobol2014::resolve_unit_raising_spec(&parts.proc_div.header, lctx);
    lctx.stmt_ec_policy = compute_stmt_ec_policy(parts.proc_div, &spec, lctx);
    let (mut es, mut ps) = lower_procedure_division(parts.proc_div, lctx);
    crate::cobol2023::expand_unit_async_performs(&mut es, &mut ps);
    crate::cobol2023::prepend_optional_apply_commit_scope(parts.env, &mut es, lctx);
    crate::cobol2014::prepend_optional_raising_contract(raising_opt, &mut es);
    emit_dangling_linkage_warnings(parts.proc_div, lctx);
    Ok(((r_plans, s_plans, s_regs, es, ps), spec, dplan))
}

/// Collects file symbols declared with `WITH LOCK ON MULTIPLE RECORDS` in `env`.
///
/// # Arguments
///
/// * `env` - Unit [`EnvironmentDivision`].
#[must_use]
fn collect_multi_record_lock_files(env: &EnvironmentDivision) -> BTreeSet<SymbolId> {
    env.input_output
        .file_control
        .iter()
        .filter(|fc| {
            fc.syntax_meta.lock_cardinality
                == coblang_syntax::ast::LockRecordCardinality::MultipleRecords
        })
        .map(|fc| fc.file_name)
        .collect()
}

/// Determines whether post-statement `HirStmt::CheckException` nodes are required for a unit.
///
/// # Arguments
///
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `spec` - Resolved [`coblang_hir::HirM13UnitSpec`].
/// * `lctx` - Active [`UnitLowerCtx`].
fn compute_stmt_ec_policy(
    proc_div: &ProcedureDivision,
    spec: &coblang_hir::HirM13UnitSpec,
    lctx: &UnitLowerCtx<'_>,
) -> StmtExceptionCheckPolicy {
    let any_fatal_cli_ec = lctx.dialect.bounds_checks.subscript
        == coblang_diag::BoundCheckToggle::EnabledFatal
        || lctx.dialect.bounds_checks.refmod == coblang_diag::BoundCheckToggle::EnabledFatal
        || lctx.dialect.bounds_checks.odo == coblang_diag::BoundCheckToggle::EnabledFatal;
    let observes_nonfatal_ec = lctx.dialect.base_dialect == coblang_common::Dialect::Cobol2023
        && crate::m13_exceptions::proc_div_observes_last_exception(proc_div, lctx.interner);
    if !spec.ec_declaratives.is_empty()
        || !lctx.unit_turns.is_empty()
        || any_fatal_cli_ec
        || observes_nonfatal_ec
        || proc_div.header.raising_span.is_some()
    {
        StmtExceptionCheckPolicy::EmitChecks
    } else {
        StmtExceptionCheckPolicy::None
    }
}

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

/// Assembles a completed [`HirProgram`] from solved divisions, procedures, and dialect flags.
///
/// # Arguments
///
/// * `parts` - Unit AST divisions.
/// * `meta` - `(unit_id, scope, pic_ctx, fallthrough_limit_pid)` tuple.
/// * `sn_tables` - Lowered `SPECIAL-NAMES` tables.
/// * `layout` - Solved `DATA DIVISION` layout.
/// * `files` - Resolved file connectors.
/// * `collections` - Lowered reports, screens, entry statements, procedures, and declaratives.
/// * `env` - Group lowering environment.
fn finalize_hir_program(
    parts: &UnitAstSlice<'_>,
    meta: (ProgramUnitId, ScopeId, PictureContext, Option<ProcedureId>),
    sn_tables: crate::special_names_hir::LoweredSpecialNames,
    layout: SolvedDataLayout,
    files: Vec<HirFileConnector>,
    collections: FinalizeProgramCollections,
    env: &mut GroupLowerEnv<'_>,
) -> HirProgram {
    let (unit_id, scope, pic_ctx, fallthrough_limit_pid) = meta;
    let (
        reports,
        report_plans,
        screen_plans,
        screen_special_regs,
        mut entry_statements,
        mut procedures,
        declaratives,
    ) = collections;
    crate::cobol2014::finalize_unit_dynamic_tables(&layout, &mut entry_statements, &mut procedures);
    let formatting = build_program_formatting(pic_ctx, env.dialect);
    let perform_style = match env.dialect.perform_style {
        PerformReturnStyle::IsoStack => HirPerformStyle::IsoStack,
        PerformReturnStyle::OsVsContinuation => HirPerformStyle::OsVsContinuation,
    };
    let odo_slide = match env.dialect.odo_slide {
        OdoSlidePolicy::FixedMaxOffsets => HirOdoSlideMode::FixedOffsets,
        OdoSlidePolicy::SlideVariablyLocated => HirOdoSlideMode::SlideOffsets,
    };
    let recursivity = if parts.attrs.recursive == Recursivity::Recursive
        || env.dialect.recursive_check_policy == coblang_diag::RecursiveCheckPolicy::Disabled
    {
        HirRecursivity::Recursive
    } else {
        HirRecursivity::NonRecursive
    };
    let initial_state = match parts.attrs.initial {
        InitialState::Resident => HirInitialState::RetainStorage,
        InitialState::Initial => HirInitialState::ResetInitial,
    };
    let (using_params, returning_item) = resolve_proc_header_params(
        &parts.proc_div.header,
        &parts.data.linkage,
        parts.span,
        scope,
        &env.symtab,
        env.interner,
        env.sink,
    );
    if parts.proc_div.span.is_some() {
        validate_any_length_formal_params(
            (&parts.data.linkage, &layout.items),
            (&using_params, returning_item),
            (&entry_statements, &procedures),
            env.interner,
            env.sink,
        );
    }
    let segment_limit = parts
        .env
        .configuration
        .segment_limit
        .unwrap_or(50)
        .clamp(1, 50);
    let arithmetic_mode = map_ast_arithmetic_mode(parts.arithmetic_mode);
    HirProgram {
        id: unit_id,
        scope,
        name: parts.name,
        formatting,
        arithmetic_mode,
        perform_style,
        segment_limit,
        odo_slide,
        recursivity,
        initial_state,
        alphabets: sn_tables.alphabets,
        collating_sequence: sn_tables.collating_sequence,
        custom_classes: sn_tables.custom_classes,
        switches: sn_tables.switches,
        files,
        data_items: layout.items,
        table_init_values: layout.table_init_values,
        pic_l_depending: layout.pic_l_depending,
        conditions_88: layout.conditions_88,
        reports,
        comm_cds: layout.comm_cds,
        report_plans,
        screen_plans,
        screen_special_regs,
        using_params,
        returning_item,
        entry_statements,
        procedures,
        fallthrough_limit_pid,
        declaratives,
        nested: Vec::new(),
        span: parts.span,
    }
}

/// Maps an optional AST [`coblang_syntax::ast::ArithmeticMode`] to [`coblang_hir::HirArithmeticMode`].
///
/// # Arguments
///
/// * `mode` - Parsed `OPTIONS. ARITHMETIC IS ...` clause value.
#[must_use]
const fn map_ast_arithmetic_mode(
    mode: Option<coblang_syntax::ast::ArithmeticMode>,
) -> coblang_hir::HirArithmeticMode {
    match mode {
        None | Some(coblang_syntax::ast::ArithmeticMode::Native) => {
            coblang_hir::HirArithmeticMode::Native
        }
        Some(coblang_syntax::ast::ArithmeticMode::Standard) => {
            coblang_hir::HirArithmeticMode::Standard
        }
        Some(coblang_syntax::ast::ArithmeticMode::StandardBinary) => {
            coblang_hir::HirArithmeticMode::StandardBinary
        }
        Some(coblang_syntax::ast::ArithmeticMode::StandardDecimal) => {
            coblang_hir::HirArithmeticMode::StandardDecimal
        }
    }
}

/// Emits `E0008TypeMismatch` when a `MOVE` targets a read-only special register (`CURRENT-DATE`, `TIME-OF-DAY`).
///
/// # Arguments
///
/// * `dst_id` - Destination [`DataItemId`].
/// * `span` - `MOVE` statement span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn reject_readonly_special_register_move_target(
    dst_id: DataItemId,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if ctx
        .layout
        .items
        .get(dst_id.as_u32() as usize)
        .is_some_and(|it| {
            it.section == coblang_hir::HirStorageSection::SpecialRegister
                && it
                    .name
                    .and_then(|s| ctx.interner.resolve_canonical(s).ok())
                    .is_some_and(|c| matches!(c, "CURRENT-DATE" | "TIME-OF-DAY"))
        })
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("invalid MOVE statement: target is a read-only special register"),
        ));
    }
}

/// Emits `E0008TypeMismatch` if either binary arithmetic operand carries a `TYPEDEF IS STRONG` nominal type.
///
/// # Arguments
///
/// * `l_hir` - Lowered LHS [`HirExpr`].
/// * `l_span` - LHS [`SourceSpan`].
/// * `r_hir` - Lowered RHS [`HirExpr`].
/// * `r_span` - RHS [`SourceSpan`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn reject_strong_typedef_arith_operands(
    l_hir: &HirExpr,
    l_span: SourceSpan,
    r_hir: &HirExpr,
    r_span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    for (h_op, sp_op) in [(l_hir, l_span), (r_hir, r_span)] {
        if let Some(st) = crate::typecheck::resolve_hir_expr_strong_type(
            h_op,
            &ctx.layout.items,
            ctx.udf_sigs,
            ctx.interner,
        ) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(sp_op),
                format!("STRONG TYPEDEF '{st}' item is not permitted in arithmetic expression"),
            ));
        }
    }
}

/// Constant-folds or lowers a `HirBinOp::Concat` (`&`) alphanumeric concatenation expression.
///
/// # Arguments
///
/// * `l_hir` - Lowered LHS [`HirExpr`].
/// * `r_hir` - Lowered RHS [`HirExpr`].
/// * `span` - Concatenation [`SourceSpan`].
#[must_use]
fn lower_concat_hir_expr(
    l_hir: HirExpr,
    r_hir: HirExpr,
    span: SourceSpan,
) -> (HirExpr, DataCategory) {
    if let (
        HirExpr::Const {
            value: HirConstValue::Bytes(lb),
            ..
        },
        HirExpr::Const {
            value: HirConstValue::Bytes(rb),
            ..
        },
    ) = (&l_hir, &r_hir)
    {
        let mut merged = Vec::with_capacity(lb.len() + rb.len());
        merged.extend_from_slice(lb);
        merged.extend_from_slice(rb);
        return (
            HirExpr::Const {
                value: HirConstValue::Bytes(merged),
                span,
            },
            DataCategory::Alphanumeric,
        );
    }
    (
        HirExpr::Binary {
            op: HirBinOp::Concat,
            lhs: Box::new(l_hir),
            rhs: Box::new(r_hir),
            span,
        },
        DataCategory::Alphanumeric,
    )
}

/// Expands a bare `PIC 1(n)` (`USAGE BIT`) data-item reference used as a boolean condition (`bit_var != B"0"`).
///
/// # Arguments
///
/// * `dref` - Bit-item [`DataRef`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn expand_bit_item_condition_ref(dref: &DataRef, ctx: &mut UnitLowerCtx<'_>) -> HirCondition {
    resolve_place(dref, ctx).map_or(HirCondition::BoolConst(HirTruthValue::False), |pl| {
        let lhs = HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
            coblang_hir::HirBitExpr::Place(Box::new(pl)),
        ))));
        let rhs = HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
            coblang_hir::HirBitExpr::Literal {
                bits: vec![b'0'],
                span: dref.span,
            },
        ))));
        HirCondition::Compare {
            op: HirRelOp::Ne,
            lhs,
            rhs,
        }
    })
}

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

/// Resolves `PROCEDURE DIVISION USING / CHAINING / RETURNING` header symbols into [`coblang_hir::HirUsingParam`]s.
///
/// # Arguments
///
/// * `header` - Parsed [`coblang_syntax::ast::ProcedureHeader`].
/// * `linkage` - Parsed `LINKAGE SECTION` entries.
/// * `prog_span` - Enclosing program span.
/// * `scope` - Program lexical scope.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn resolve_proc_header_params(
    header: &coblang_syntax::ast::ProcedureHeader,
    linkage: &[coblang_syntax::ast::DataEntry],
    prog_span: SourceSpan,
    scope: ScopeId,
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> (Vec<coblang_hir::HirUsingParam>, Option<DataItemId>) {
    use coblang_hir::{
        HirParamLengthMode, HirParamOptionality, HirParamSource, HirPassingMode, HirUsingParam,
    };

    let mut using_out =
        resolve_using_param_slice(&header.using_params, linkage, scope, symtab, interner, sink);
    for &ch_sym in &header.chaining_params {
        if let Some(ResolvedSymbol::DataItem(item)) =
            symtab.resolve_symbol(scope, ch_sym, &[], prog_span, interner, sink)
        {
            using_out.push(HirUsingParam {
                source: HirParamSource::Chaining,
                mode: HirPassingMode::ByReference,
                optionality: HirParamOptionality::Required,
                length_mode: HirParamLengthMode::Fixed,
                item,
                span: prog_span,
            });
        }
    }
    let ret_item = header.returning.and_then(|rsym| {
        if interner.resolve_canonical(rsym).ok() == Some("OMITTED") {
            return None;
        }
        match symtab.resolve_symbol(scope, rsym, &[], prog_span, interner, sink) {
            Some(ResolvedSymbol::DataItem(id)) => Some(id),
            _ => None,
        }
    });
    (using_out, ret_item)
}

/// Recursively collects [`DataItemId`]s bound by `HirStmt::AltEntry` (`ENTRY ... USING`) statements.
///
/// # Arguments
///
/// * `stmts` - Statement list to scan.
/// * `out` - Accumulator set of formal parameter [`DataItemId`]s.
fn collect_alt_entry_formal_items(stmts: &[HirStmt], out: &mut BTreeSet<DataItemId>) {
    for stmt in stmts {
        match stmt {
            HirStmt::AltEntry(spec) => {
                out.extend(spec.using_params.iter().map(|p| p.item));
            }
            HirStmt::Sentence { body, .. } => collect_alt_entry_formal_items(body, out),
            HirStmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_alt_entry_formal_items(then_body, out);
                collect_alt_entry_formal_items(else_body, out);
            }
            HirStmt::Loop {
                body, cycle_step, ..
            } => {
                collect_alt_entry_formal_items(body, out);
                collect_alt_entry_formal_items(cycle_step, out);
            }
            _ => {}
        }
    }
}

/// Validates that every `LINKAGE SECTION` `ANY LENGTH` / `ANY NUMERIC` item is a formal parameter (`syn_misc/0055`).
///
/// # Arguments
///
/// * `data` - `(linkage_entries, solved_hir_items)` pair.
/// * `header_params` - `(using_params, returning_item)` pair from `PROCEDURE DIVISION`.
/// * `proc_body` - `(entry_statements, procedures)` pair scanned for `ENTRY ... USING`.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_any_length_formal_params(
    data: (&[coblang_syntax::ast::DataEntry], &[HirDataItem]),
    header_params: (&[coblang_hir::HirUsingParam], Option<DataItemId>),
    proc_body: (&[HirStmt], &[HirParagraph]),
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    use coblang_syntax::ast::{DataEntryName, LengthVariability};

    let (linkage, items) = data;
    let (using_params, returning_item) = header_params;
    let (entry_statements, procedures) = proc_body;

    let mut formal_items: BTreeSet<DataItemId> = using_params.iter().map(|p| p.item).collect();
    if let Some(ret_id) = returning_item {
        formal_items.insert(ret_id);
    }
    collect_alt_entry_formal_items(entry_statements, &mut formal_items);
    for proc_def in procedures {
        collect_alt_entry_formal_items(&proc_def.statements, &mut formal_items);
    }
    let formal_syms: BTreeSet<SymbolId> = formal_items
        .into_iter()
        .filter_map(|id| items.get(id.as_u32() as usize).and_then(|it| it.name))
        .collect();
    for entry in linkage {
        if matches!(
            entry.flags.length_mode,
            LengthVariability::AnyLength | LengthVariability::AnyNumeric
        ) && let DataEntryName::Named(sym) = entry.name
            && !formal_syms.contains(&sym)
        {
            let orig = interner.resolve_original(sym).unwrap_or("item");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(entry.span),
                format!("'{orig}' ANY LENGTH item must be a formal parameter"),
            ));
        }
    }
}

/// Derives [`HirProgramFormatting`] from `SPECIAL-NAMES` `PictureContext` and `DialectConfig`.
///
/// # Arguments
///
/// * `pic_ctx` - Active `SPECIAL-NAMES` picture context.
/// * `dialect` - Active dialect configuration.
#[must_use]
fn build_program_formatting(
    pic_ctx: PictureContext,
    dialect: &DialectConfig,
) -> HirProgramFormatting {
    crate::m17_charset::build_m17_program_formatting(pic_ctx, dialect)
}

/// Lowers all sentences, paragraphs, sections, and declaratives inside `proc_div`.
///
/// # Arguments
///
/// * `proc_div` - AST procedure division.
/// * `lctx` - Unit lowering context.
fn lower_procedure_division(
    proc_div: &ProcedureDivision,
    lctx: &mut UnitLowerCtx<'_>,
) -> (Vec<HirStmt>, Vec<HirParagraph>) {
    lctx.decl_region = crate::m13_exceptions::DeclarativeRegion::NormalBody;
    lctx.active_proc_label.clear();
    let mut entry_statements = Vec::new();
    let proc_start_off = proc_div.span.map_or(0, |s| s.start.as_u32());
    lctx.flush_turns_up_to(proc_start_off, &mut entry_statements);
    entry_statements.extend(lower_sentence_list(&proc_div.initial_sentences, lctx));
    let mut procedures = Vec::new();
    let mut proc_idx = 0_u32;

    for para in &proc_div.paragraphs {
        let pid = ProcedureId::new(proc_idx);
        proc_idx += 1;
        lctx.active_proc_label = lctx
            .interner
            .resolve_original(para.name)
            .unwrap_or("")
            .to_owned();
        let mut statements = Vec::new();
        lctx.emit_lexical_turn_sync(para.span.start.as_u32(), &mut statements);
        statements.extend(lower_sentence_list(&para.sentences, lctx));
        procedures.push(HirParagraph {
            id: pid,
            name: para.name,
            kind: HirProcKind::Paragraph,
            segment_priority: 0,
            section_end: pid,
            statements,
            span: para.span,
        });
    }

    for sec in &proc_div.sections {
        let sec_prio = sec.segment_priority.unwrap_or(0).min(99);
        let sec_pid = ProcedureId::new(proc_idx);
        let para_count = u32::try_from(sec.paragraphs.len()).unwrap_or(0);
        let sec_last_pid = ProcedureId::new(proc_idx + para_count);
        proc_idx += 1;
        let sec_label = lctx
            .interner
            .resolve_original(sec.name)
            .unwrap_or("")
            .to_owned();
        lctx.active_proc_label.clone_from(&sec_label);
        let mut sec_stmts = Vec::new();
        lctx.emit_lexical_turn_sync(sec.span.start.as_u32(), &mut sec_stmts);
        sec_stmts.extend(lower_sentence_list(&sec.initial_sentences, lctx));
        procedures.push(HirParagraph {
            id: sec_pid,
            name: sec.name,
            kind: HirProcKind::SectionHeader,
            segment_priority: sec_prio,
            section_end: sec_last_pid,
            statements: sec_stmts,
            span: sec.span,
        });
        for para in &sec.paragraphs {
            let pid = ProcedureId::new(proc_idx);
            proc_idx += 1;
            let p_orig = lctx.interner.resolve_original(para.name).unwrap_or("");
            lctx.active_proc_label = format!("{p_orig} OF {sec_label}");
            let mut statements = Vec::new();
            lctx.emit_lexical_turn_sync(para.span.start.as_u32(), &mut statements);
            statements.extend(lower_sentence_list(&para.sentences, lctx));
            procedures.push(HirParagraph {
                id: pid,
                name: para.name,
                kind: HirProcKind::Paragraph,
                segment_priority: sec_prio,
                section_end: sec_last_pid,
                statements,
                span: para.span,
            });
        }
    }

    lower_declarative_sections(&proc_div.declaratives, &mut proc_idx, &mut procedures, lctx);

    (entry_statements, procedures)
}

/// Lowers `DECLARATIVES` sections and their subordinate paragraphs into [`HirParagraph`] entries.
///
/// # Arguments
///
/// * `declaratives` - Parsed `DECLARATIVES` sections.
/// * `proc_idx` - Monotonic `ProcedureId` counter.
/// * `procedures` - Output [`HirParagraph`] accumulator.
/// * `lctx` - Unit lowering context.
fn lower_declarative_sections(
    declaratives: &[coblang_syntax::ast::DeclarativeSection],
    proc_idx: &mut u32,
    procedures: &mut Vec<HirParagraph>,
    lctx: &mut UnitLowerCtx<'_>,
) {
    lctx.decl_region = crate::m13_exceptions::DeclarativeRegion::InDeclaratives;
    for decl in declaratives {
        let decl_pid = ProcedureId::new(*proc_idx);
        *proc_idx += 1;
        let decl_label = lctx
            .interner
            .resolve_original(decl.name)
            .unwrap_or("")
            .to_owned();
        lctx.active_proc_label.clone_from(&decl_label);
        let mut decl_stmts = Vec::new();
        lctx.emit_lexical_turn_sync(decl.span.start.as_u32(), &mut decl_stmts);
        decl_stmts.extend(lower_sentence_list(&decl.initial_sentences, lctx));
        let para_count = u32::try_from(decl.paragraphs.len()).unwrap_or(0);
        let decl_last_pid = ProcedureId::new(decl_pid.as_u32() + para_count);
        procedures.push(HirParagraph {
            id: decl_pid,
            name: decl.name,
            kind: HirProcKind::SectionHeader,
            segment_priority: 0,
            section_end: decl_last_pid,
            statements: decl_stmts,
            span: decl.span,
        });
        for para in &decl.paragraphs {
            let pid = ProcedureId::new(*proc_idx);
            *proc_idx += 1;
            let p_orig = lctx.interner.resolve_original(para.name).unwrap_or("");
            lctx.active_proc_label = format!("{p_orig} OF {decl_label}");
            let mut statements = Vec::new();
            lctx.emit_lexical_turn_sync(para.span.start.as_u32(), &mut statements);
            statements.extend(lower_sentence_list(&para.sentences, lctx));
            procedures.push(HirParagraph {
                id: pid,
                name: para.name,
                kind: HirProcKind::Paragraph,
                segment_priority: 0,
                section_end: decl_last_pid,
                statements,
                span: para.span,
            });
        }
    }
}

/// Registers `SPECIAL-NAMES` alphabets, classes, symbolic characters, switches, and devices in `symtab`.
///
/// # Arguments
///
/// * `env` - AST environment division.
/// * `alphabets` - Compiled `SPECIAL-NAMES` alphabet tables.
/// * `switches` - Compiled `SPECIAL-NAMES` switch specifications.
/// * `scope` - Owning scope.
/// * `symtab` - Symbol table.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner.
fn register_special_names(
    env: &EnvironmentDivision,
    alphabets: &[HirAlphabetTable],
    switches: &[HirSwitchSpec],
    scope: ScopeId,
    symtab: &mut SymbolTable,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) {
    let sn = &env.configuration.special_names;
    symtab.scope_mut(scope).into_iter().for_each(|sc| {
        for cls in &sn.classes {
            sc.custom_classes.insert(cls.name);
        }
        for alpha in &sn.alphabets {
            sc.alphabets.insert(alpha.name);
        }
    });
    for dev in &sn.devices {
        symtab.register_device_mnemonic(scope, dev.mnemonic, dev.system_device);
    }
    for sw in switches {
        for (opt_sym, expected) in [
            (sw.on_cond, HirTruthValue::True),
            (sw.off_cond, HirTruthValue::False),
            (sw.mnemonic, HirTruthValue::True),
        ] {
            if let Some(cond_sym) = opt_sym {
                symtab.insert_symbol(
                    scope,
                    cond_sym,
                    SymbolCandidate {
                        target: ResolvedSymbol::SwitchCondition {
                            switch_index: sw.index,
                            expected,
                        },
                        qualifiers: Vec::new(),
                        visibility: GlobalVisibility::Local,
                    },
                );
            }
        }
    }
    for sym_ch in &sn.symbolic_chars {
        for (nm, ord_sym) in sym_ch.names.iter().zip(&sym_ch.ordinals) {
            let ord_one_based = interner
                .resolve_original(*ord_sym)
                .ok()
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(1);
            let ord_u8 = crate::m17_charset::resolve_symbolic_char_byte(
                ord_one_based,
                sym_ch.alphabet,
                alphabets,
            );
            symtab.insert_symbol(
                scope,
                *nm,
                SymbolCandidate {
                    target: ResolvedSymbol::Constant(HirConstValue::Bytes(vec![ord_u8])),
                    qualifiers: Vec::new(),
                    visibility: GlobalVisibility::Local,
                },
            );
        }
    }
    for loc_decl in &sn.locales {
        let loc_str = interner
            .resolve_original(loc_decl.locale_name)
            .unwrap_or("C");
        symtab.insert_symbol(
            scope,
            loc_decl.mnemonic,
            SymbolCandidate {
                target: ResolvedSymbol::Constant(HirConstValue::Bytes(loc_str.as_bytes().to_vec())),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    for sc_decl in &sn.symbolic_constants {
        if let Some(cval) =
            crate::m17_charset::atom_to_hir_const_m17(&sc_decl.value, scope, symtab, dialect)
        {
            symtab.insert_symbol(
                scope,
                sc_decl.name,
                SymbolCandidate {
                    target: ResolvedSymbol::Constant(cval),
                    qualifiers: Vec::new(),
                    visibility: GlobalVisibility::Local,
                },
            );
        }
    }
}

/// Extracts [`PictureContext`] (`DECIMAL-POINT` & `CURRENCY`) from `SPECIAL-NAMES`.
///
/// # Arguments
///
/// * `env` - AST environment division.
/// * `interner` - Symbol interner.
#[must_use]
fn extract_picture_context(env: &EnvironmentDivision, interner: &SymbolInterner) -> PictureContext {
    PictureContext::from_special_names(&env.configuration.special_names, interner)
}

/// Registers all paragraphs and sections in `proc_div` into `symtab` in exact sequential `ProcedureId` order,
///
/// returning a parallel `Vec<ProcedureId>` mapping each `ProcedureId` to its `PERFORM`-expanded end procedure
/// (`section_end` when naming a `SECTION`, or `id` itself when naming a `Paragraph`).
///
/// # Arguments
///
/// * `proc_div` - AST procedure division.
/// * `scope` - Owning scope.
/// * `symtab` - Symbol table.
fn register_procedures(
    proc_div: &ProcedureDivision,
    scope: ScopeId,
    symtab: &mut SymbolTable,
) -> Vec<ProcedureId> {
    let mut section_ends = Vec::new();
    symtab.scope_mut(scope).into_iter().for_each(|sc| {
        let mut pid = 0_u32;
        for para in &proc_div.paragraphs {
            let id = ProcedureId::new(pid);
            sc.procedures.push(ProcedureEntry {
                id,
                name: para.name,
                section: None,
            });
            section_ends.push(id);
            pid += 1;
        }
        for sec in &proc_div.sections {
            let sec_id = ProcedureId::new(pid);
            let para_cnt = u32::try_from(sec.paragraphs.len()).unwrap_or(0);
            let sec_end = ProcedureId::new(pid + para_cnt);
            sc.procedures.push(ProcedureEntry {
                id: sec_id,
                name: sec.name,
                section: None,
            });
            section_ends.push(sec_end);
            pid += 1;
            for para in &sec.paragraphs {
                let id = ProcedureId::new(pid);
                sc.procedures.push(ProcedureEntry {
                    id,
                    name: para.name,
                    section: Some(sec.name),
                });
                section_ends.push(id);
                pid += 1;
            }
        }
        for decl in &proc_div.declaratives {
            let decl_id = ProcedureId::new(pid);
            let para_cnt = u32::try_from(decl.paragraphs.len()).unwrap_or(0);
            let decl_end = ProcedureId::new(pid + para_cnt);
            sc.procedures.push(ProcedureEntry {
                id: decl_id,
                name: decl.name,
                section: None,
            });
            section_ends.push(decl_end);
            pid += 1;
            for para in &decl.paragraphs {
                let id = ProcedureId::new(pid);
                sc.procedures.push(ProcedureEntry {
                    id,
                    name: para.name,
                    section: Some(decl.name),
                });
                section_ends.push(id);
                pid += 1;
            }
        }
    });
    section_ends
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

/// Walks `parent` and `redefines` links to the primary `01`/`77` root [`DataItemId`].
///
/// # Arguments
///
/// * `id` - Starting [`DataItemId`].
/// * `items` - Unit [`HirDataItem`] arena.
#[must_use]
fn primary_root_data_item_id(mut id: DataItemId, items: &[HirDataItem]) -> DataItemId {
    while let Some(next) = items
        .get(id.as_u32() as usize)
        .and_then(|it| it.parent.or(it.redefines))
    {
        id = next;
    }
    id
}

/// Emits `-Wlinkage` warnings for referenced primary `LINKAGE` roots not bound by `USING`, `RETURNING`, `BASED`, or `SET ADDRESS OF`.
///
/// # Arguments
///
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `lctx` - Active [`UnitLowerCtx`].
fn emit_dangling_linkage_warnings(proc_div: &ProcedureDivision, lctx: &mut UnitLowerCtx<'_>) {
    let mut bound_roots: BTreeSet<SymbolId> = proc_div
        .header
        .using_params
        .iter()
        .map(|u| u.name)
        .chain(proc_div.header.chaining_params.iter().copied())
        .chain(proc_div.header.returning)
        .collect();
    let header_syms: Vec<SymbolId> = bound_roots.iter().copied().collect();
    for sym in header_syms {
        if let Some(ResolvedSymbol::DataItem(did)) =
            lctx.symtab.resolve_symbol_silent(lctx.scope, sym, &[])
        {
            lctx.bound_items.insert(did);
        }
    }
    for &bid in &lctx.bound_items {
        let rid = primary_root_data_item_id(bid, &lctx.layout.items);
        if let Some(nm) = lctx
            .layout
            .items
            .get(rid.as_u32() as usize)
            .and_then(|it| it.name)
        {
            bound_roots.insert(nm);
        }
    }
    let referenced_roots: BTreeSet<DataItemId> = lctx
        .referenced_items
        .iter()
        .map(|&id| primary_root_data_item_id(id, &lctx.layout.items))
        .collect();
    crate::typecheck::validate_referenced_dangling_linkage_items(
        &lctx.layout.items,
        &bound_roots,
        &BTreeSet::new(),
        &referenced_roots,
        lctx.interner,
        lctx.sink,
    );
}

impl UnitLowerCtx<'_> {
    /// Looks up a pre-interned builtin [`SymbolId`] by static canonical key.
    ///
    /// # Arguments
    ///
    /// * `name` - Static canonical symbol key.
    #[must_use]
    pub(crate) fn builtins_get(&self, name: &'static str) -> SymbolId {
        self.builtins.get(name)
    }

    /// Interns `"<unit_orig_name>; <active_proc_label>"` for `EXCEPTION-LOCATION` formatting.
    pub(crate) fn current_location_prefix_sym(&mut self) -> SymbolId {
        let prefix = format!("{}; {}", self.unit_orig_name, self.active_proc_label);
        self.interner.intern(&prefix).unwrap_or(self.builtins.zero)
    }

    /// Emits any pending `unit_turns` with `byte_offset <= limit_offset` into `out`.
    ///
    /// # Arguments
    ///
    /// * `limit_offset` - Inclusive source byte offset.
    /// * `out` - Output [`HirStmt`] vector.
    pub(crate) fn flush_turns_up_to(&mut self, limit_offset: u32, out: &mut Vec<HirStmt>) {
        while let Some((off, stmt)) = self.unit_turns.get(self.turn_cursor) {
            if *off <= limit_offset {
                out.push(HirStmt::SetTurn(stmt.clone()));
                self.turn_cursor += 1;
            } else {
                break;
            }
        }
    }

    /// Re-synchronizes lexical `>>TURN` state at paragraph/section entry when multiple `>>TURN`
    /// directives exist in the unit (so out-of-order `PERFORM` paragraphs observe lexical `>>TURN` state).
    ///
    /// # Arguments
    ///
    /// * `entry_offset` - Paragraph/section header byte offset.
    /// * `out` - Output [`HirStmt`] vector.
    pub(crate) fn emit_lexical_turn_sync(&mut self, entry_offset: u32, out: &mut Vec<HirStmt>) {
        self.flush_turns_up_to(entry_offset, out);
        if self.unit_turns.len() <= 1 {
            return;
        }
        for (off, turn_stmt) in &self.unit_turns {
            if *off <= entry_offset {
                out.push(HirStmt::SetTurn(turn_stmt.clone()));
            } else {
                break;
            }
        }
    }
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

/// Exhaustively lowers and typechecks a single AST [`Stmt`], appending desugared [`HirStmt`]s to `out`.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_one_stmt(stmt: &Stmt, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    let stmt_sp = stmt.span();
    ctx.flush_turns_up_to(stmt_sp.start.as_u32(), out);
    crate::typecheck::validate_stmt_constant_mutations(
        stmt,
        ctx.layout,
        ctx.scope,
        ctx.symtab,
        ctx.interner,
        ctx.sink,
    );
    lower_arith_or_move_partition(stmt, out, ctx);
    lower_flow_or_display_partition(stmt, out, ctx);
    lower_checked_high_partition_a(stmt, out, ctx);
    lower_checked_high_partition_b(stmt, out, ctx);
    lower_pure_high_partition(stmt, out, ctx);
    if ctx.stmt_ec_policy == StmtExceptionCheckPolicy::EmitChecks
        && let Some(verb_key) = stmt_ec_check_verb_key(stmt)
    {
        let location_sym = ctx.current_location_prefix_sym();
        let statement_sym = ctx.builtins_get(verb_key);
        out.push(HirStmt::CheckException(
            coblang_hir::HirCheckExceptionStmt {
                location_sym,
                statement_sym,
                span: stmt_sp,
            },
        ));
    }
}

/// Returns the canonical verb key when `stmt` is an elementary action capable of raising a runtime `EC-*`.
///
/// # Arguments
///
/// * `stmt` - AST [`Stmt`].
#[must_use]
const fn stmt_ec_check_verb_key(stmt: &Stmt) -> Option<&'static str> {
    match stmt {
        Stmt::Move { .. } => Some("MOVE"),
        Stmt::Compute { size_error, .. }
            if size_error.on_size_error.is_empty() && size_error.not_on_size_error.is_empty() =>
        {
            Some("COMPUTE")
        }
        Stmt::Add { size_error, .. }
            if size_error.on_size_error.is_empty() && size_error.not_on_size_error.is_empty() =>
        {
            Some("ADD")
        }
        Stmt::Subtract { size_error, .. }
            if size_error.on_size_error.is_empty() && size_error.not_on_size_error.is_empty() =>
        {
            Some("SUBTRACT")
        }
        Stmt::Multiply { size_error, .. }
            if size_error.on_size_error.is_empty() && size_error.not_on_size_error.is_empty() =>
        {
            Some("MULTIPLY")
        }
        Stmt::Divide { size_error, .. }
            if size_error.on_size_error.is_empty() && size_error.not_on_size_error.is_empty() =>
        {
            Some("DIVIDE")
        }
        Stmt::Display { .. } => Some("DISPLAY"),
        Stmt::Accept { .. } => Some("ACCEPT"),
        Stmt::Call { handlers, .. }
            if handlers.on_event.is_empty() && handlers.not_on_event.is_empty() =>
        {
            Some("CALL")
        }
        Stmt::StringVerb { handlers, .. }
            if handlers.on_event.is_empty() && handlers.not_on_event.is_empty() =>
        {
            Some("STRING")
        }
        Stmt::Unstring { handlers, .. }
            if handlers.on_event.is_empty() && handlers.not_on_event.is_empty() =>
        {
            Some("UNSTRING")
        }
        Stmt::Inspect { .. } => Some("INSPECT"),
        Stmt::Invoke { .. } => Some("INVOKE"),
        Stmt::Set { .. } => Some("SET"),
        Stmt::Allocate { .. } => Some("ALLOCATE"),
        Stmt::Free { .. } => Some("FREE"),
        Stmt::Commit { .. } => Some("COMMIT"),
        Stmt::Rollback { .. } => Some("ROLLBACK"),
        Stmt::Cobol2023(spec) => match &**spec {
            coblang_syntax::ast::Cobol2023StmtAst::AsyncCall(s)
                if s.handlers.on_event.is_empty() && s.handlers.not_on_event.is_empty() =>
            {
                Some("CALL")
            }
            coblang_syntax::ast::Cobol2023StmtAst::AsyncWait(s)
                if s.handlers.on_event.is_empty() && s.handlers.not_on_event.is_empty() =>
            {
                Some("WAIT")
            }
            coblang_syntax::ast::Cobol2023StmtAst::McsSend(s)
                if s.handlers.on_event.is_empty() && s.handlers.not_on_event.is_empty() =>
            {
                Some("SEND")
            }
            coblang_syntax::ast::Cobol2023StmtAst::McsReceive(s)
                if s.handlers.on_event.is_empty() && s.handlers.not_on_event.is_empty() =>
            {
                Some("RECEIVE")
            }
            _ => None,
        },
        _ => None,
    }
}

/// Lowers arithmetic (`ADD`, `SUBTRACT`, `MULTIPLY`, `DIVIDE`, `COMPUTE`), `MOVE`, and `SET` statements.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_arith_or_move_partition(stmt: &Stmt, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    match stmt {
        Stmt::Add {
            mode,
            operands,
            to_giving_mid,
            to_targets,
            giving_targets,
            size_error,
            span,
        } => lower_add_stmt(
            &AddParts {
                mode: *mode,
                operands,
                to_giving_mid: to_giving_mid.as_ref(),
                to_targets,
                giving_targets,
                size_error,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Subtract {
            mode,
            subtrahends,
            from_giving_minuend,
            from_targets,
            giving_targets,
            size_error,
            span,
        } => lower_subtract_stmt(
            &SubtractParts {
                mode: *mode,
                subtrahends,
                from_giving_minuend: from_giving_minuend.as_ref(),
                from_targets,
                giving_targets,
                size_error,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Multiply {
            lhs,
            rhs,
            by_targets,
            giving_targets,
            size_error,
            span,
        } => lower_multiply_stmt(
            &MultiplyParts {
                lhs,
                rhs: rhs.as_ref(),
                by_targets,
                giving_targets,
                size_error,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Divide {
            orientation,
            lhs,
            rhs,
            into_targets,
            giving_targets,
            remainder,
            size_error,
            span,
        } => lower_divide_stmt(
            &DivideParts {
                orientation: *orientation,
                lhs,
                rhs: rhs.as_ref(),
                into_targets,
                giving_targets,
                remainder: remainder.as_ref(),
                size_error,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Compute {
            targets,
            expr,
            size_error,
            span,
        } => lower_compute_stmt(targets, expr, size_error, *span, out, ctx),
        Stmt::Move {
            mode,
            source,
            targets,
            span,
        } => lower_move_stmt(*mode, source, targets, *span, out, ctx),
        Stmt::Set { actions, span } => lower_set_stmt(actions, *span, out, ctx),
        _ => {}
    }
}

/// Lowers `DISPLAY`, `IF`, `PERFORM`, `GO TO`, `CALL`, `GOBACK`, and `STOP` statements.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_flow_or_display_partition(
    stmt: &Stmt,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Stmt::Display {
            operands,
            upon,
            advancing,
            screen_ext,
            handlers,
            span,
        } => {
            let p_ctx = ctx.pic_ctx;
            let s_cat = ctx.screen_catalog;
            if !crate::m19_screen::try_lower_m19_display_stmt(
                &crate::m19_screen::ScreenDisplayLowerReq {
                    operands,
                    upon: *upon,
                    advancing: *advancing,
                    screen_ext: screen_ext.as_deref(),
                    handlers,
                    span: *span,
                },
                p_ctx,
                s_cat,
                out,
                ctx,
            ) {
                lower_display_stmt(operands, *upon, *advancing, handlers, *span, out, ctx);
            }
        }
        Stmt::If {
            condition,
            then_body,
            else_body,
            span,
        } => lower_if_stmt(condition, then_body, else_body, *span, out, ctx),
        Stmt::PerformOutofLine {
            start,
            thru,
            control,
            span,
        } => lower_perform_out_of_line(start, thru.as_ref(), control, *span, out, ctx),
        Stmt::PerformInline {
            control,
            body,
            span,
        } => lower_perform_inline(control, body, *span, out, ctx),
        Stmt::GoTo {
            targets,
            depending_on,
            span,
        } => lower_goto_stmt(targets, depending_on.as_ref(), *span, out, ctx),
        Stmt::GoToEntry {
            targets,
            depending_on,
            span,
        } => lower_goto_entry_stmt(targets, depending_on.as_ref(), *span, out, ctx),
        Stmt::Continue {
            after_seconds: None,
            span,
        } => crate::m13_exceptions::emit_continue_trace_hook_if_needed(*span, out, ctx),
        Stmt::Call {
            callee,
            args,
            returning,
            handlers,
            span,
        } => lower_call_stmt((callee, args, returning), handlers, *span, out, ctx),
        Stmt::Goback { returning, span } => lower_goback_stmt(returning.as_ref(), *span, out, ctx),
        Stmt::Stop { kind, span } => lower_stop_stmt(kind, *span, out, ctx),
        _ => {}
    }
}

/// Lowers reference-validated high-level verbs (`ACCEPT` through `INSPECT`).
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_checked_high_partition_a(stmt: &Stmt, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    match stmt {
        Stmt::Accept {
            target,
            source,
            screen_ext,
            handlers,
            span,
        } => {
            lower_checked_accept_stmt(
                target,
                source,
                screen_ext.as_deref(),
                handlers,
                *span,
                out,
                ctx,
            );
        }
        Stmt::AcceptOmitted(spec) => {
            let p_ctx = ctx.pic_ctx;
            crate::m19_screen::lower_m19_accept_omitted(spec, p_ctx, out, ctx);
        }
        Stmt::Allocate {
            target,
            unit,
            initialized,
            returning,
            span,
        } => {
            crate::m11_pointers::lower_allocate_stmt(
                target,
                *unit,
                initialized,
                returning.as_ref(),
                *span,
                out,
                ctx,
            );
        }
        Stmt::Alter { pairs, span } => {
            lower_alter_stmt(pairs, *span, out, ctx);
        }
        Stmt::Cancel { targets, span } => {
            crate::m11_pointers::lower_cancel_stmt(targets, *span, out, ctx);
        }
        Stmt::Evaluate {
            subjects,
            branches,
            when_other,
            span,
        } => {
            lower_evaluate_stmt(subjects, branches, when_other, *span, out, ctx);
        }
        Stmt::Exhibit {
            named,
            changed,
            operands,
            upon,
            span,
        } => {
            crate::m09a_verbs::lower_exhibit_stmt(
                &crate::m09a_verbs::ExhibitStmtSpec {
                    named: *named,
                    changed: *changed,
                    operands,
                    upon: *upon,
                    span: *span,
                },
                out,
                ctx,
            );
        }
        Stmt::Free { targets, span } => {
            crate::m11_pointers::lower_free_stmt(targets, *span, out, ctx);
        }
        Stmt::Initialize {
            targets,
            filler,
            value_mode,
            replacing,
            span,
        } => {
            lower_initialize_stmt(targets, *filler, *value_mode, replacing, *span, out, ctx);
        }
        Stmt::Inspect {
            target,
            operations,
            span,
        } => {
            crate::m10_strings::lower_inspect_stmt(target, operations, *span, out, ctx);
        }
        _ => {}
    }
}

/// Dispatches a validated `ACCEPT` statement between Milestone M19 screen TUI `ACCEPT` and standard stream/environment `ACCEPT`.
///
/// # Arguments
///
/// * `target` - `ACCEPT` target data or screen reference.
/// * `source` - `ACCEPT` source classification.
/// * `screen_ext` - Optional extended screen `ACCEPT` clauses.
/// * `handlers` - `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
/// * `span` - Statement source span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_checked_accept_stmt(
    target: &DataRef,
    source: &coblang_syntax::ast::AcceptSource,
    screen_ext: Option<&coblang_syntax::ast::ScreenAcceptStmtAst>,
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let p_ctx = ctx.pic_ctx;
    let s_cat = ctx.screen_catalog;
    if !crate::m19_screen::try_lower_m19_accept_stmt(
        &crate::m19_screen::ScreenAcceptLowerReq {
            target,
            source,
            screen_ext,
            handlers,
            span,
        },
        p_ctx,
        s_cat,
        out,
        ctx,
    ) {
        crate::m10_strings::lower_accept_stmt(target, source, handlers, span, out, ctx);
    }
}

/// Lowers reference-validated I/O, search, and string high-level verbs (`READ` through `WRITE`).
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_checked_high_partition_b(stmt: &Stmt, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    match stmt {
        Stmt::Read {
            file,
            direction,
            into,
            key,
            lock_mode,
            retry,
            handlers,
            span,
        } => crate::m14_fileio::lower_read_stmt(
            &crate::m14_fileio::ReadStmtParts {
                file: *file,
                direction: *direction,
                into: into.as_ref(),
                key: key.as_ref(),
                lock_mode: *lock_mode,
                retry: Some(retry),
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Rewrite {
            record,
            target_mode,
            from,
            lock_mode,
            retry,
            handlers,
            span,
        } => crate::m14_fileio::lower_rewrite_stmt(
            &crate::m14_fileio::RewriteStmtParts {
                record,
                target_mode: *target_mode,
                from: from.as_ref(),
                lock_mode: *lock_mode,
                retry: Some(retry),
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Search {
            mode,
            table,
            varying,
            at_end,
            when_arms,
            span,
        } => crate::m9_tables::lower_search_stmt(
            &crate::m9_tables::SearchStmtParts {
                mode: *mode,
                table,
                varying: varying.as_ref(),
                at_end,
                when_arms,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::StringVerb {
            groups,
            into,
            pointer,
            handlers,
            span,
        } => {
            crate::m10_strings::lower_string_stmt(
                groups,
                into,
                pointer.as_ref(),
                handlers,
                *span,
                out,
                ctx,
            );
        }
        _ => lower_checked_high_partition_c(stmt, out, ctx),
    }
}

/// Lowers `UNSTRING`, `VALIDATE`, and `WRITE` statements.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_checked_high_partition_c(stmt: &Stmt, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    match stmt {
        Stmt::Unstring {
            source,
            delimiters,
            targets,
            pointer,
            tallying,
            handlers,
            span,
        } => {
            crate::m10_strings::lower_unstring_stmt(
                &crate::m10_strings::UnstringStmtParts {
                    source,
                    delimiters,
                    targets,
                    pointer: pointer.as_ref(),
                    tallying: tallying.as_ref(),
                    handlers,
                    span: *span,
                },
                out,
                ctx,
            );
        }
        Stmt::Validate { targets, span } => {
            crate::m09a_verbs::lower_validate_stmt(targets, *span, out, ctx);
        }
        Stmt::Cobol2023(spec) => {
            crate::cobol2023::lower_cobol2023_stmt(spec, out, ctx);
        }
        Stmt::Write {
            record,
            target_mode,
            from,
            advancing,
            handler_kind,
            handlers,
            span,
        } => crate::m14_fileio::lower_write_stmt(
            &crate::m14_fileio::WriteStmtParts {
                record,
                target_mode: *target_mode,
                from: from.as_ref(),
                advancing: advancing.as_ref(),
                handler_kind: *handler_kind,
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        _ => {}
    }
}

/// Lowers pure tag-stamped M8–M20 high-level verbs (`CLOSE` through `XML-PARSE`).
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_pure_high_partition(stmt: &Stmt, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    match stmt {
        Stmt::Close {
            files,
            dispositions,
            span,
        } => crate::m14_fileio::lower_close_stmt(files, dispositions, *span, out, ctx),
        Stmt::Comm(spec) => crate::comm_sema::lower_comm_stmt(spec, out, ctx),
        Stmt::Commit { span } => crate::m09a_verbs::lower_tx_control_stmt(
            crate::m09a_verbs::TxControlKind::Commit,
            *span,
            out,
            ctx,
        ),
        Stmt::Continue {
            after_seconds: Some(sec_expr),
            span,
        } => crate::m09a_verbs::lower_continue_after_stmt(sec_expr, *span, out, ctx),
        Stmt::Delete {
            files,
            kind,
            handlers,
            span,
        } => crate::m14_fileio::lower_delete_stmt(files, *kind, handlers, *span, out, ctx),
        Stmt::Enter { span, .. } => {
            crate::m13_exceptions::emit_continue_trace_hook_if_needed(*span, out, ctx);
        }
        Stmt::Entry {
            entry_name,
            using_params,
            span,
        } => crate::m09a_verbs::lower_entry_stmt(*entry_name, using_params, *span, out, ctx),
        Stmt::Exit { kind, span } => lower_exit_stmt(kind, *span, out, ctx),
        Stmt::Generate { target, span } => {
            let r_cat = ctx.report_catalog;
            crate::m18_report::lower_generate_stmt(*target, *span, r_cat, out, ctx);
        }
        Stmt::Initiate { reports, span } => {
            let r_cat = ctx.report_catalog;
            crate::m18_report::lower_initiate_stmt(reports, *span, r_cat, out, ctx);
        }
        Stmt::Invoke {
            receiver,
            method,
            args,
            returning,
            span,
        } => crate::m20_xml_json_oo::lower_invoke_stmt(
            receiver,
            method,
            args,
            returning.as_ref(),
            *span,
            out,
            ctx,
        ),
        Stmt::JsonGenerate {
            destination,
            source,
            count_in,
            name_mappings,
            suppress_clauses,
            converting_clauses,
            handlers,
            span,
        } => crate::m20_xml_json_oo::lower_json_generate_stmt(
            &crate::m20_xml_json_oo::JsonGenParts {
                destination,
                source,
                count_in: count_in.as_ref(),
                name_mappings,
                suppress_clauses,
                converting_clauses,
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        _ => lower_pure_high_partition_b(stmt, out, ctx),
    }
}

/// Lowers `EXIT` variants (`EXIT PROGRAM`, `EXIT FUNCTION`, `EXIT METHOD`, `EXIT PARAGRAPH/SECTION/PERFORM`).
///
/// # Arguments
///
/// * `kind` - Parsed [`ExitKind`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_exit_stmt(
    kind: &ExitKind,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match kind {
        ExitKind::PlainEndpoint => {}
        ExitKind::Program(ret_opt) => {
            if ret_opt.is_some() && ctx.dialect.disabled_registers.contains("RETURN-CODE") {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0009DialectUnconformable,
                    Some(span),
                    String::from("RETURNING/GIVING not allowed for non-returning runtime elements"),
                ));
            }
            out.push(HirStmt::Return {
                mode: HirReturnMode::ExitProgram,
                code: ret_opt.as_ref().map(|r| lower_expr_with_cat(r, ctx).0),
                span,
            });
        }
        ExitKind::Function | ExitKind::Method => out.push(HirStmt::Return {
            mode: HirReturnMode::Goback,
            code: None,
            span,
        }),
        ExitKind::Paragraph => emit_flow_exit(HirFlowExitKind::ExitParagraph, span, out),
        ExitKind::Section => emit_flow_exit(HirFlowExitKind::ExitSection, span, out),
        ExitKind::PerformBreak => emit_flow_exit(HirFlowExitKind::ExitPerformBreak, span, out),
        ExitKind::PerformCycle => emit_flow_exit(HirFlowExitKind::ExitPerformCycle, span, out),
    }
}

/// Lowers `JSON-PARSE` through `SORT-TABLE` high-level verbs.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_pure_high_partition_b(stmt: &Stmt, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    match stmt {
        Stmt::JsonParse {
            source,
            destination,
            detail,
            name_mappings,
            suppress_clauses,
            converting_clauses,
            handlers,
            span,
        } => crate::m20_xml_json_oo::lower_json_parse_stmt(
            &crate::m20_xml_json_oo::JsonParseParts {
                source,
                destination,
                detail: *detail,
                name_mappings,
                suppress_clauses,
                converting_clauses,
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Merge {
            sd_file,
            keys,
            collating_sequence,
            using_files,
            giving_files,
            output_proc,
            span,
        } => crate::m14_fileio::lower_merge_file_stmt(
            &crate::m14_fileio::MergeFileParts {
                sd_file: *sd_file,
                keys,
                collating_sequence: *collating_sequence,
                using_files,
                giving_files,
                output_proc: output_proc.as_ref(),
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::NextSentence { span } => emit_flow_exit(HirFlowExitKind::NextSentence, *span, out),
        Stmt::Open {
            entries,
            options,
            retries,
            span,
        } => crate::m14_fileio::lower_open_stmt(entries, options, retries, *span, out, ctx),
        Stmt::Raise { target, span } => {
            crate::m13_exceptions::lower_raise_stmt(target.as_ref(), *span, out, ctx);
        }
        Stmt::Release { record, from, span } => {
            crate::m14_fileio::lower_release_stmt(record, from.as_ref(), *span, out, ctx);
        }
        Stmt::Resume { target, span } => {
            crate::m13_exceptions::lower_resume_stmt(
                target.as_ref(),
                ctx.decl_region,
                ctx.normal_proc_cnt,
                *span,
                out,
                ctx,
            );
        }
        Stmt::Return {
            sd_file,
            into,
            handlers,
            header_end_span,
            span,
        } => {
            crate::m14_fileio::lower_return_stmt(
                *sd_file,
                into.as_ref(),
                handlers,
                *header_end_span,
                *span,
                out,
                ctx,
            );
        }
        Stmt::Rollback { span } => crate::m09a_verbs::lower_tx_control_stmt(
            crate::m09a_verbs::TxControlKind::Rollback,
            *span,
            out,
            ctx,
        ),
        Stmt::Seek { file, span } => {
            crate::m14_fileio::lower_seek_stmt(*file, *span, ctx);
        }
        _ => lower_pure_high_partition_c(stmt, out, ctx),
    }
}

/// Lowers `SORT` through `UNLOCK` high-level verbs.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_pure_high_partition_c(stmt: &Stmt, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    match stmt {
        Stmt::SortFile {
            sd_file,
            keys,
            duplicates_in_order,
            collating_sequence,
            using_files,
            input_proc,
            giving_files,
            output_proc,
            span,
        } => crate::m14_fileio::lower_sort_file_stmt(
            &crate::m14_fileio::SortFileParts {
                sd_file: *sd_file,
                keys,
                duplicates_in_order: *duplicates_in_order,
                collating_sequence: *collating_sequence,
                using_files,
                input_proc: input_proc.as_ref(),
                giving_files,
                output_proc: output_proc.as_ref(),
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::SortTable {
            table,
            keys,
            duplicates_in_order,
            collating_sequence,
            span,
        } => lower_sort_table_or_file_fallback(
            table,
            keys,
            *duplicates_in_order,
            *collating_sequence,
            *span,
            out,
            ctx,
        ),
        Stmt::Start {
            file,
            key_rel,
            position,
            key_length,
            handlers,
            span,
        } => crate::m14_fileio::lower_start_stmt(
            &crate::m14_fileio::StartStmtParts {
                file: *file,
                key_rel: key_rel.as_ref(),
                position: *position,
                key_length: key_length.as_ref(),
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::Suppress { span } => {
            crate::m18_report::lower_suppress_stmt(*span, out, ctx);
        }
        Stmt::Terminate { reports, span } => {
            let r_cat = ctx.report_catalog;
            crate::m18_report::lower_terminate_stmt(reports, *span, r_cat, out, ctx);
        }
        Stmt::Transform {
            target,
            from,
            to,
            span,
        } => crate::m10_strings::lower_transform_stmt(target, from, to, *span, out, ctx),
        Stmt::Unlock { file, span } => {
            crate::m14_fileio::lower_unlock_stmt(*file, *span, out, ctx);
        }
        _ => lower_pure_high_partition_d(stmt, out, ctx),
    }
}

/// Routes `Stmt::SortTable` to file `SORT` diagnostics when `table` resolves to a file connector, or table `SORT` otherwise.
///
/// # Arguments
///
/// * `table` - Target [`DataRef`].
/// * `keys` - Parsed `(KeyOrder, Vec<DataRef>)` key clauses.
/// * `duplicates_in_order` - `WITH DUPLICATES IN ORDER` toggle.
/// * `collating_sequence` - Optional `COLLATING SEQUENCE` symbol.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_sort_table_or_file_fallback(
    table: &DataRef,
    keys: &[(coblang_syntax::ast::KeyOrder, Vec<DataRef>)],
    duplicates_in_order: TruthValue,
    collating_sequence: Option<SymbolId>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if table.name.qualifiers.is_empty()
        && table.subscripts.is_empty()
        && table.refmod.is_none()
        && matches!(
            ctx.symtab
                .resolve_symbol_silent(ctx.scope, table.name.base, &[]),
            Some(ResolvedSymbol::File(_))
        )
    {
        crate::m14_fileio::lower_sort_file_stmt(
            &crate::m14_fileio::SortFileParts {
                sd_file: table.name.base,
                keys,
                duplicates_in_order,
                collating_sequence,
                using_files: &[],
                input_proc: None,
                giving_files: &[],
                output_proc: None,
                span,
            },
            out,
            ctx,
        );
    } else {
        crate::m9_tables::lower_sort_table_stmt(table, keys, collating_sequence, span, out, ctx);
    }
}

/// Lowers `XML-GENERATE` and `XML-PARSE` high-level verbs.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_pure_high_partition_d(stmt: &Stmt, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    match stmt {
        Stmt::XmlGenerate {
            destination,
            source,
            count_in,
            encoding,
            xml_declaration,
            attributes,
            namespace,
            namespace_prefix,
            name_mappings,
            type_mappings,
            suppress_clauses,
            handlers,
            end_span,
            span,
        } => crate::m20_xml_json_oo::lower_xml_generate_stmt(
            &crate::m20_xml_json_oo::XmlGenParts {
                destination,
                source,
                count_in: count_in.as_ref(),
                encoding: encoding.as_deref(),
                xml_declaration: *xml_declaration,
                attributes: *attributes,
                namespace: namespace.as_deref(),
                namespace_prefix: namespace_prefix.as_deref(),
                name_mappings,
                type_mappings,
                suppress_clauses,
                handlers,
                end_span: *end_span,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::XmlParse {
            source,
            encoding,
            validating,
            validating_kind,
            processing_proc,
            handlers,
            span,
            ..
        } => crate::m20_xml_json_oo::lower_xml_parse_stmt(
            &crate::m20_xml_json_oo::XmlParseParts {
                source,
                encoding: encoding.as_ref(),
                validating: validating.as_ref(),
                validating_kind: *validating_kind,
                processing_proc,
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        _ => {}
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

/// Checks whether `item_id` corresponds to a `LINKAGE SECTION` `ANY LENGTH` parameter.
///
/// # Arguments
///
/// * `item_id` - Candidate [`DataItemId`].
/// * `ctx` - Unit lowering context.
#[must_use]
fn is_any_length_linkage_item(item_id: DataItemId, ctx: &UnitLowerCtx<'_>) -> bool {
    use coblang_syntax::ast::{DataEntryName, LengthVariability};

    ctx.layout
        .items
        .get(item_id.as_u32() as usize)
        .and_then(|it| it.name)
        .is_some_and(|sym| {
            ctx.linkage_entries.iter().any(|e| {
                matches!(
                    e.flags.length_mode,
                    LengthVariability::AnyLength | LengthVariability::AnyNumeric
                ) && matches!(e.name, DataEntryName::Named(s) if s == sym)
            })
        })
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

/// Validates and emits a standard `MOVE` from `src_info` into a single destination `dst_ref`.
///
/// # Arguments
///
/// * `src_info` - Pre-lowered [`LoweredMoveSource`].
/// * `dst_ref` - Destination AST [`DataRef`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_single_move_target(
    src_info: &LoweredMoveSource<'_>,
    dst_ref: &DataRef,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(mut dst_place) = resolve_place(dst_ref, ctx) else {
        return;
    };
    let dst_strong =
        crate::typecheck::resolve_item_strong_type(dst_place.item, &ctx.layout.items, ctx.interner);
    crate::typecheck::validate_strong_typedef_pair(
        src_info.src_strong,
        dst_strong.as_deref(),
        "MOVE",
        span,
        ctx.sink,
    );
    reject_readonly_special_register_move_target(dst_place.item, span, ctx);
    let dst_cat = dst_place.effective_ty.category();
    let dst_definition = ctx
        .layout
        .items
        .get(dst_place.item.as_u32() as usize)
        .and_then(|it| {
            let dname = it
                .name
                .and_then(|s| ctx.interner.resolve_original(s).ok())?;
            Some((it.span, dname, it.total_byte_size))
        });
    crate::typecheck::validate_dialect_move_semantics_with_dst(
        &DialectMoveCheckReq {
            src_expr: src_info.source,
            src_hir: src_info.src_hir,
            cats: (src_info.src_cat, dst_cat),
            dst_def: dst_definition,
        },
        Some(ctx.interner),
        ctx.dialect,
        span,
        ctx.sink,
    );
    let is_move_ibm = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::MoveIbm)
        == Some(&coblang_diag::FeatureDisposition::Ok);
    if is_move_ibm {
        dst_place.check_mask = dst_place.check_mask.union(ExceptionCheckMask::MOVE_IBM);
    } else {
        check_move_storage_overlap(
            &MoveOverlapOperands {
                src_expr: src_info.source,
                src_hir: src_info.src_hir,
                dst_ref,
                dst_place: &dst_place,
            },
            ctx.layout,
            Some((ctx.scope, ctx.symtab)),
            ctx.interner,
            ctx.dialect.constant_folding,
            span,
            ctx.sink,
        );
    }
    let dst_src = adapt_dialect_figurative_move(
        src_info.source,
        src_info.emit_src,
        dst_cat,
        &mut dst_place,
        span,
        ctx,
    );
    out.push(HirStmt::Move {
        src: dst_src,
        dst: dst_place,
        span,
    });
}

/// Applies Micro Focus `ZERO`-substitution, `-fno-move-non-numeric-lit-to-numeric-is-zero` / ACUCOBOL-GT raw-byte fill,
/// and `MOVE ALL '<digits>'` numeric tiling semantics (`run_misc/0144` & `0145`).
///
/// # Arguments
///
/// * `source` - AST source expression.
/// * `emit_src` - Lowered HIR source expression.
/// * `dst_cat` - Destination [`DataCategory`].
/// * `dst_place` - Mutable destination [`HirPlace`].
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
fn adapt_dialect_figurative_move(
    source: &Expr,
    emit_src: &HirExpr,
    dst_cat: DataCategory,
    dst_place: &mut HirPlace,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirExpr {
    let base_dialect = ctx.dialect.base_dialect;
    let non_num_is_zero = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::MoveNonNumericLitToNumericIsZero)
        != Some(&coblang_diag::FeatureDisposition::Error);
    if let HirExpr::Const {
        value: HirConstValue::Figurative(fig),
        ..
    } = emit_src
    {
        match fig {
            HirFigurative::Space
            | HirFigurative::LowValue
            | HirFigurative::HighValue
            | HirFigurative::Quote => {
                if base_dialect == coblang_common::Dialect::MicroFocus
                    && non_num_is_zero
                    && matches!(dst_cat, DataCategory::Numeric | DataCategory::NumericEdited)
                {
                    return HirExpr::Const {
                        value: HirConstValue::Figurative(HirFigurative::Zero),
                        span,
                    };
                }
                if (base_dialect == coblang_common::Dialect::Acu
                    || (base_dialect == coblang_common::Dialect::MicroFocus && !non_num_is_zero))
                    && dst_cat == DataCategory::Numeric
                {
                    let raw_len = dst_place.effective_ty.static_byte_size().max(1);
                    dst_place.effective_ty = coblang_hir::HirType::Alphanumeric {
                        byte_len: raw_len,
                        justified: coblang_hir::JustifiedSpec::Left,
                    };
                }
            }
            HirFigurative::All(pat) if dst_cat == DataCategory::Numeric && !pat.is_empty() => {
                if pat.iter().all(u8::is_ascii_digit) {
                    let target_digits = match &dst_place.effective_ty {
                        coblang_hir::HirType::ZonedDecimal { digits, scale, .. }
                        | coblang_hir::HirType::PackedDecimal { digits, scale, .. }
                        | coblang_hir::HirType::BinaryInt { digits, scale, .. } => {
                            if scale.get() == 0 {
                                usize::from(digits.get().max(1))
                            } else {
                                0_usize
                            }
                        }
                        // All remaining `DataCategory::Numeric` types are `FloatBinary` / `FloatDecimal`.
                        _ => 38_usize,
                    };
                    if target_digits > 0 {
                        let mut tiled = String::with_capacity(target_digits);
                        for i in 0..target_digits {
                            let b = pat.get(i % pat.len()).copied().unwrap_or(b'0');
                            tiled.push(char::from(b));
                        }
                        let sym = ctx.interner.intern(&tiled).unwrap_or(ctx.builtins.zero);
                        return HirExpr::Const {
                            value: HirConstValue::Decimal {
                                text: sym,
                                scale: ScaleFactor::ZERO,
                                sign: HirDecimalSign::UnsignedOrEmbedded,
                            },
                            span,
                        };
                    }
                } else if base_dialect == coblang_common::Dialect::Acu
                    || (base_dialect == coblang_common::Dialect::MicroFocus && !non_num_is_zero)
                {
                    let raw_len = dst_place.effective_ty.static_byte_size().max(1);
                    dst_place.effective_ty = coblang_hir::HirType::Alphanumeric {
                        byte_len: raw_len,
                        justified: coblang_hir::JustifiedSpec::Left,
                    };
                }
            }
            _ => {}
        }
    }
    if let Some(hp_octal) = try_adapt_hp_octal_move(source, dst_place, span, ctx) {
        return hp_octal;
    }
    emit_src.clone()
}

/// Coerces an HP COBOL `%octal` literal `MOVE` source to a decimal integer or NUL-padded byte buffer.
///
/// # Arguments
///
/// * `source` - Original AST source expression.
/// * `dst_place` - Destination [`HirPlace`].
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
fn try_adapt_hp_octal_move(
    source: &Expr,
    dst_place: &HirPlace,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirExpr> {
    let Expr::Literal {
        atom:
            ValueAtom::String {
                bytes,
                prefix: coblang_syntax::StringPrefix::HpOctal,
            },
        ..
    } = source
    else {
        return None;
    };
    if matches!(
        dst_place.effective_ty,
        coblang_hir::HirType::BinaryInt { .. }
            | coblang_hir::HirType::PackedDecimal { .. }
            | coblang_hir::HirType::FloatBinary { .. }
            | coblang_hir::HirType::FloatDecimal { .. }
    ) {
        let num = crate::m17_charset::hp_octal_bytes_to_u128(bytes);
        let sym = ctx
            .interner
            .intern(&num.to_string())
            .unwrap_or(ctx.builtins.zero);
        return Some(HirExpr::Const {
            value: HirConstValue::Decimal {
                text: sym,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            },
            span,
        });
    }
    if matches!(
        dst_place.effective_ty,
        coblang_hir::HirType::Alphanumeric { .. } | coblang_hir::HirType::Group { .. }
    ) {
        let cap = dst_place
            .effective_ty
            .static_byte_size_for_target(ctx.dialect.pointer_width) as usize;
        let mut padded = bytes.clone();
        if padded.len() < cap {
            padded.resize(cap, 0x00);
        }
        return Some(HirExpr::Const {
            value: HirConstValue::Bytes(padded),
            span,
        });
    }
    None
}

/// Lowers `DISPLAY` statements.
///
/// # Arguments
///
/// * `operands` - Displayed operand expressions.
/// * `upon` - Optional `UPON` device/mnemonic symbol.
/// * `advancing` - Line advancing mode.
/// * `handlers` - Exception handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_display_stmt(
    operands: &[Expr],
    upon: Option<SymbolId>,
    advancing: DisplayAdvancing,
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut ops: Vec<HirExpr> = operands
        .iter()
        .map(|op| {
            let (e, cat) = lower_expr_with_cat(op, ctx);
            if cat == DataCategory::ObjectReference {
                crate::m20_xml_json_oo::emit_invalid_display_object_ref(op, ctx);
            }
            e
        })
        .collect();
    let stmt_end = span.start.as_u32().saturating_add(span.len.as_u32());
    if ops.len() == 1
        && advancing == DisplayAdvancing::AdvanceLine
        && upon.is_none()
        && handlers.on_event.is_empty()
        && handlers.not_on_event.is_empty()
        && ctx
            .turn_directives
            .iter()
            .any(|d| d.exception_names.iter().any(|n| n == "EC-BOUND-FATAL"))
        && let Some(HirExpr::Place(pl)) = ops.first_mut()
        && !pl.subscripts.is_empty()
        && stmt_end > pl.span.start.as_u32().saturating_add(pl.span.len.as_u32())
    {
        pl.span = SourceSpan::new(
            span.file_id,
            coblang_common::ByteOffset::new(stmt_end.saturating_sub(1)),
            coblang_common::ByteLength::new(1),
            span.expansion_id,
        );
    }
    let (on_exception, not_on_exception) = lower_event_handlers(handlers, ctx);
    let device = if let Some(dev_sym) = upon {
        crate::special_names_hir::validate_accept_display_device(
            dev_sym,
            crate::special_names_hir::DeviceIoDirection::DisplayOutput,
            span,
            crate::special_names_hir::SpecialNamesCheckEnv {
                scope: ctx.scope,
                symtab: ctx.symtab,
                dialect: ctx.dialect,
                interner: ctx.interner,
            },
            ctx.sink,
        );
        let resolved_sym = ctx
            .device_map
            .iter()
            .find(|d| d.mnemonic == dev_sym)
            .map_or(dev_sym, |d| d.system_device);
        let dev_name = ctx.interner.resolve_canonical(resolved_sym).unwrap_or("");
        if let Some(env_target) = match dev_name {
            "ENVIRONMENT-NAME" => Some(HirEnvTargetKind::EnvironmentName),
            "ENVIRONMENT-VALUE" => Some(HirEnvTargetKind::EnvironmentValue),
            "ARGUMENT-NUMBER" => Some(HirEnvTargetKind::ArgumentNumber),
            "COMMAND-LINE" => Some(HirEnvTargetKind::CommandLine),
            _ => None,
        } {
            out.push(HirStmt::DisplayEnv {
                operands: ops,
                target: env_target,
                span,
            });
            return;
        }
        match dev_name {
            "SYSERR" | "STDERR" => HirDisplayDevice::Stderr,
            "PRINTER" | "SYSLST" => HirDisplayDevice::Printer,
            "SYSPUNCH" | "SYSPCH" => HirDisplayDevice::Syspunch,
            _ => HirDisplayDevice::Stdout,
        }
    } else {
        HirDisplayDevice::Stdout
    };
    let hir_adv = match advancing {
        DisplayAdvancing::AdvanceLine => HirAdvancing::AdvanceLine,
        DisplayAdvancing::NoAdvancing => HirAdvancing::NoAdvancing,
    };
    if on_exception.is_empty() && not_on_exception.is_empty() {
        out.push(HirStmt::Display {
            operands: ops,
            device,
            advancing: hir_adv,
            span,
        });
    } else {
        out.push(HirStmt::DisplayGuarded {
            operands: ops,
            device,
            advancing: hir_adv,
            on_exception,
            not_on_exception,
            span,
        });
    }
}

/// Lowers `IF ... THEN ... ELSE ...` statements.
///
/// # Arguments
///
/// * `condition` - Guard condition.
/// * `then_body` - True branch statements.
/// * `else_body` - False branch statements.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_if_stmt(
    condition: &Condition,
    then_body: &[Stmt],
    else_body: &[Stmt],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let static_cond = eval_static_condition(
        condition,
        Some((ctx.scope, ctx.symtab)),
        ctx.interner,
        ctx.dialect.constant_folding,
    );
    crate::typecheck::validate_condition_diagnostics_with_folding(
        condition,
        (ctx.scope, ctx.symtab),
        &ctx.layout.items,
        &ctx.layout.conditions_88,
        ctx.dialect.constant_folding,
        ctx.interner,
        ctx.sink,
    );
    let cond = lower_condition(condition, ctx);
    let mut tb = Vec::new();
    let mut eb = Vec::new();
    if static_cond == Some(false) {
        run_in_dead_branch(ctx, |c| lower_stmt_slice(then_body, &mut tb, c));
    } else {
        lower_stmt_slice(then_body, &mut tb, ctx);
    }
    if static_cond == Some(true) {
        run_in_dead_branch(ctx, |c| lower_stmt_slice(else_body, &mut eb, c));
    } else {
        lower_stmt_slice(else_body, &mut eb, ctx);
    }
    out.push(HirStmt::If {
        cond,
        then_body: tb,
        else_body: eb,
        span,
    });
}

/// Enters a statically unreachable branch, returning `Some((diag_idx, prev_ignored))` when
/// error downgrading is enabled or `None` under `-fno-remove-unreachable`.
///
/// # Arguments
///
/// * `ctx` - Unit lowering context.
fn enter_dead_branch(ctx: &UnitLowerCtx<'_>) -> Option<(usize, bool)> {
    if ctx.dialect.dead_code_policy == coblang_diag::DeadCodePolicy::RetainUnreachable {
        return None;
    }
    let diag_idx = ctx.sink.diagnostics().len();
    let is_werror = ctx
        .sink
        .warning_policy()
        .classify(WarningGroup::IgnoredError)
        == Some(coblang_common::DiagnosticSeverity::Error);
    let prev_ignored = ctx
        .symtab
        .set_in_ignored_branch(ctx.symtab.in_ignored_branch() || !is_werror);
    Some((diag_idx, prev_ignored))
}

/// Restores `symtab` ignored-branch state and downgrades diagnostics emitted since `saved`.
///
/// # Arguments
///
/// * `ctx` - Unit lowering context.
/// * `saved` - Saved `(diag_idx, prev_ignored)` state from [`enter_dead_branch`].
fn leave_dead_branch(ctx: &mut UnitLowerCtx<'_>, saved: Option<(usize, bool)>) {
    if let Some((diag_idx, prev_ignored)) = saved {
        let _ignored = ctx.symtab.set_in_ignored_branch(prev_ignored);
        ctx.sink
            .downgrade_errors_since(diag_idx, WarningGroup::IgnoredError);
    }
}

/// Executes `f` inside a statically unreachable branch, downgrading emitted errors under
/// [`WarningGroup::IgnoredError`] unless `-fno-remove-unreachable` is active.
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

/// Lowers inline `PERFORM ... END-PERFORM` loops.
///
/// # Arguments
///
/// * `control` - Loop control specification.
/// * `body` - Loop body statements.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_perform_inline(
    control: &PerformControl,
    body: &[Stmt],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    crate::m8_flow::emit_perform_inline_with_dead_check(control, body, span, out, ctx);
}

/// Lowers `GO TO` and `GO TO ... DEPENDING ON` statements.
///
/// # Arguments
///
/// * `targets` - Target procedure references.
/// * `depending_on` - Optional dispatch index expression.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_goto_stmt(
    targets: &[QualifiedName],
    depending_on: Option<&Expr>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let cur_sec = crate::m8_flow::current_section_symbol(ctx);
    let mut pids = Vec::with_capacity(targets.len());
    for t in targets {
        if let Some(pid) = ctx.symtab.resolve_procedure_in_section(
            crate::symbols::SectionProcedureLookup {
                scope: ctx.scope,
                name: t.base,
                section_qual: t.qualifiers.first().copied(),
                current_section: cur_sec,
                emit_goto_warnings: true,
                span: t.span,
            },
            ctx.interner,
            ctx.sink,
        ) {
            crate::m13_exceptions::validate_declarative_proc_ref(
                ctx.decl_region,
                crate::m13_exceptions::ProcRefTransferKind::GoToOrAlter,
                pid,
                t.base,
                ctx.normal_proc_cnt,
                t.span,
                ctx,
            );
            pids.push(pid);
        }
    }
    let dep = depending_on.map(|d| lower_expr_with_cat(d, ctx).0);
    out.push(HirStmt::Jump {
        targets: pids,
        depending_on: dep,
        span,
    });
}

/// Registers synthesized signed 32-bit `COMP-5` loop counters for flattened `PERFORM ... TIMES`
/// statements containing `ENTRY FOR GO TO` (`run_misc/0187`).
///
/// # Arguments
///
/// * `goto_counters` - `(SymbolId, SourceSpan)` list of synthesized loop counters.
/// * `scope` - Unit lexical [`ScopeId`].
/// * `layout` - Mutable [`SolvedDataLayout`].
/// * `symtab` - Mutable [`SymbolTable`].
fn register_goto_counter_items(
    goto_counters: &[(SymbolId, SourceSpan)],
    scope: ScopeId,
    layout: &mut SolvedDataLayout,
    symtab: &mut SymbolTable,
) {
    let d9 = coblang_common::DigitCount::try_new(9).unwrap_or(coblang_common::DigitCount::ONE);
    for &(cnt_sym, sp) in goto_counters {
        let next_off = layout
            .items
            .iter()
            .filter(|it| {
                it.parent.is_none() && it.section == coblang_hir::HirStorageSection::WorkingStorage
            })
            .map(|it| it.byte_offset.as_u32().saturating_add(it.total_byte_size))
            .max()
            .unwrap_or(0);
        let new_id = DataItemId::new(u32::try_from(layout.items.len()).unwrap_or(0));
        layout.items.push(HirDataItem {
            id: new_id,
            scope,
            name: Some(cnt_sym),
            level: coblang_common::LevelNumber::Independent77,
            parent: None,
            children: Vec::new(),
            section: coblang_hir::HirStorageSection::WorkingStorage,
            ty: coblang_hir::HirType::BinaryInt {
                byte_width: 4,
                digits: d9,
                scale: ScaleFactor::ZERO,
                sign: coblang_hir::Signedness::Signed,
                endian: coblang_hir::BinaryEndianness::Native,
                trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
            },
            byte_offset: coblang_common::ByteOffset::new(next_off),
            total_byte_size: 4,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span: sp,
        });
        symtab.insert_symbol(
            scope,
            cnt_sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(new_id),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
}

/// Lowers `GO [TO] ENTRY name ... [DEPENDING ON expr]` statements (`run_misc/0187`).
///
/// # Arguments
///
/// * `targets` - Target `(entry_name_sym, span)` pairs.
/// * `depending_on` - Optional 1-based dispatch index expression.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_goto_entry_stmt(
    targets: &[(SymbolId, SourceSpan)],
    depending_on: Option<&Expr>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let cur_sec = crate::m8_flow::current_section_symbol(ctx);
    let mut pids = Vec::with_capacity(targets.len());
    for &(sym, t_sp) in targets {
        let raw = ctx.interner.resolve_original(sym).unwrap_or("").to_owned();
        let p_sym = ctx
            .interner
            .intern(&format!("__COBLANG_ALT_ENTRY_GOTO_{raw}"))
            .unwrap_or(sym);
        if let Some(pid) = ctx.symtab.resolve_procedure_in_section(
            crate::symbols::SectionProcedureLookup {
                scope: ctx.scope,
                name: p_sym,
                section_qual: None,
                current_section: cur_sec,
                emit_goto_warnings: true,
                span: t_sp,
            },
            ctx.interner,
            ctx.sink,
        ) {
            pids.push(pid);
        }
    }
    let dep = depending_on.map(|d| lower_expr_with_cat(d, ctx).0);
    out.push(HirStmt::Jump {
        targets: pids,
        depending_on: dep,
        span,
    });
}

/// Lowers `CALL` statements.
///
/// # Arguments
///
/// * `call_sig` - `(callee, args, returning)` tuple.
/// * `handlers` - `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_call_stmt(
    call_sig: (&Expr, &[CallArg], &coblang_syntax::ast::CallReturning),
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    crate::m11_pointers::lower_m11_call_stmt(call_sig, handlers, span, out, ctx);
}

/// Lowers `GOBACK` statements.
///
/// # Arguments
///
/// * `returning` - Optional returning expression.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_goback_stmt(
    returning: Option<&Expr>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if returning.is_some()
        && !ctx.is_function_unit
        && ctx.dialect.disabled_registers.contains("RETURN-CODE")
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            String::from("RETURNING/GIVING not allowed for non-returning runtime elements"),
        ));
    }
    let code = returning.map(|r| lower_expr_with_cat(r, ctx).0);
    out.push(HirStmt::Return {
        mode: HirReturnMode::Goback,
        code,
        span,
    });
}

/// Lowers `STOP` statements.
///
/// # Arguments
///
/// * `kind` - `STOP RUN` vs `STOP literal`.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_stop_stmt(
    kind: &StopKind,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    crate::m09a_verbs::lower_stop_stmt_m09a(kind, span, out, ctx);
}

/// Validates and lowers `SET` statements.
///
/// # Arguments
///
/// * `actions` - `SET` sub-operations.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_set_stmt(
    actions: &[coblang_syntax::ast::SetAction],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    lower_set_actions(actions, span, out, ctx);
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

/// Counts binary arithmetic operators (`+`, `-`, `*`, `/`, `**`) inside `expr`.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
#[must_use]
fn count_arith_binops(expr: &HirExpr) -> usize {
    match expr {
        HirExpr::Neg(inner) => count_arith_binops(inner),
        HirExpr::Binary {
            op: HirBinOp::Add | HirBinOp::Sub | HirBinOp::Mul | HirBinOp::Div | HirBinOp::Pow,
            lhs,
            rhs,
            ..
        } => 1 + count_arith_binops(lhs) + count_arith_binops(rhs),
        _ => 0,
    }
}

/// Emits the `-farithmetic-osvs` intermediate-precision diagnostic when `expr` contains 2+ arithmetic ops (`run_misc/0172, 0173`).
///
/// # Arguments
///
/// * `expr` - Lowered arithmetic [`HirExpr`].
/// * `span` - Diagnostic span.
/// * `ctx` - Unit lowering context.
fn maybe_warn_osvs_arith_expr(expr: &HirExpr, span: SourceSpan, ctx: &mut UnitLowerCtx<'_>) {
    if is_arithmetic_osvs(ctx.dialect) && count_arith_binops(expr) >= 2 {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Others,
            Some(span),
            String::from("precision of result may change with arithmetic-osvs"),
        ));
    }
}

/// Lowers a `COMPUTE` statement.
///
/// # Arguments
///
/// * `targets` - Rounded destination list.
/// * `expr` - Right-hand arithmetic expression.
/// * `size_error` - Size error handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_compute_stmt(
    targets: &[RoundedTarget],
    expr: &Expr,
    size_error: &SizeErrorHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (e_hir, _) = lower_arith_operand_expr(expr, ctx);
    maybe_warn_osvs_arith_expr(&e_hir, span, ctx);
    let tlist = resolve_giving_targets(targets, ctx);
    let (on_se, not_se) = lower_size_error(size_error, ctx);
    out.push(HirStmt::AssignArith {
        targets: tlist,
        expr: e_hir,
        on_size_error: on_se,
        not_on_size_error: not_se,
        span,
    });
}

/// Lowers an `ADD` statement.
///
/// # Arguments
///
/// * `parts` - Borrowed `ADD` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_add_stmt(parts: &AddParts<'_>, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    if parts.mode == CorrespondingMode::Table {
        validate_table_arith_operands_and_targets(
            parts.operands,
            parts.to_giving_mid,
            parts.to_targets,
            parts.giving_targets,
            ctx,
        );
        return;
    }
    if parts.mode == CorrespondingMode::Corresponding {
        lower_arith_corresponding(
            parts.operands,
            parts.to_targets,
            HirBinOp::Add,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
        return;
    }
    let sum_expr = fold_arith_operands(parts.operands, HirBinOp::Add, parts.span, ctx);
    if parts.giving_targets.is_empty() {
        if is_arithmetic_osvs(ctx.dialect) && count_arith_binops(&sum_expr) >= 1 {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(parts.span),
                String::from("precision of result may change with arithmetic-osvs"),
            ));
        }
        emit_inplace_arith_targets(
            parts.to_targets,
            &sum_expr,
            HirBinOp::Add,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
    } else {
        let total = if let Some(mid) = parts.to_giving_mid {
            let (m_hir, m_cat) = lower_arith_operand_expr(mid, ctx);
            validate_arith_category(
                m_cat,
                EditedTargetPolicy::StrictNumeric,
                mid.span(),
                ctx.sink,
            );
            HirExpr::Binary {
                op: HirBinOp::Add,
                lhs: Box::new(sum_expr),
                rhs: Box::new(m_hir),
                span: parts.span,
            }
        } else {
            sum_expr
        };
        maybe_warn_osvs_arith_expr(&total, parts.span, ctx);
        let tlist = resolve_giving_targets(parts.giving_targets, ctx);
        let (on_se, not_se) = lower_size_error(parts.size_error, ctx);
        out.push(HirStmt::AssignArith {
            targets: tlist,
            expr: total,
            on_size_error: on_se,
            not_on_size_error: not_se,
            span: parts.span,
        });
    }
}

/// Validates numeric category on `ADD TABLE` / `SUBTRACT TABLE` slice operands (`syn_misc/0090`).
///
/// # Arguments
///
/// * `operands` - Source table expressions.
/// * `mid_operand` - Optional `TO b` / `FROM b` middle expression before `GIVING`.
/// * `inplace_targets` - In-place `TO` / `FROM` destination targets.
/// * `giving_targets` - `GIVING` destination targets.
/// * `ctx` - Unit lowering context.
fn validate_table_arith_operands_and_targets(
    operands: &[Expr],
    mid_operand: Option<&Expr>,
    inplace_targets: &[RoundedTarget],
    giving_targets: &[RoundedTarget],
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut check_dref = |dref: &DataRef, allow_edited: bool| {
        if let Some(pl) =
            resolve_place_with_policy(dref, SubscriptArityPolicy::AllowPartialTableSlice, ctx)
        {
            let cat = pl.effective_ty.category();
            let ok = matches!(
                cat,
                DataCategory::Numeric | DataCategory::Index | DataCategory::BooleanBit
            ) || (allow_edited && cat == DataCategory::NumericEdited);
            if !ok {
                let orig = ctx
                    .interner
                    .resolve_original(dref.name.base)
                    .unwrap_or("item");
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(dref.span),
                    format!("'{orig}' is not numeric"),
                ));
            }
        }
    };
    for op in operands.iter().chain(mid_operand) {
        if let Expr::Data(dref) = op {
            check_dref(dref, false);
        }
    }
    for rt in inplace_targets {
        check_dref(&rt.target, false);
    }
    for rt in giving_targets {
        check_dref(&rt.target, true);
    }
}

/// Lowers a `SUBTRACT` statement.
///
/// # Arguments
///
/// * `parts` - Borrowed `SUBTRACT` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_subtract_stmt(
    parts: &SubtractParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if parts.mode == CorrespondingMode::Table {
        validate_table_arith_operands_and_targets(
            parts.subtrahends,
            parts.from_giving_minuend,
            parts.from_targets,
            parts.giving_targets,
            ctx,
        );
        return;
    }
    if parts.mode == CorrespondingMode::Corresponding {
        lower_arith_corresponding(
            parts.subtrahends,
            parts.from_targets,
            HirBinOp::Sub,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
        return;
    }
    let sub_sum = fold_arith_operands(parts.subtrahends, HirBinOp::Add, parts.span, ctx);
    if parts.giving_targets.is_empty() {
        if is_arithmetic_osvs(ctx.dialect) && count_arith_binops(&sub_sum) >= 1 {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Others,
                Some(parts.span),
                String::from("precision of result may change with arithmetic-osvs"),
            ));
        }
        emit_inplace_arith_targets(
            parts.from_targets,
            &sub_sum,
            HirBinOp::Sub,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
    } else if let Some(minuend) = parts.from_giving_minuend {
        let (m_hir, m_cat) = lower_arith_operand_expr(minuend, ctx);
        validate_arith_category(
            m_cat,
            EditedTargetPolicy::StrictNumeric,
            minuend.span(),
            ctx.sink,
        );
        let combined = HirExpr::Binary {
            op: HirBinOp::Sub,
            lhs: Box::new(m_hir),
            rhs: Box::new(sub_sum),
            span: parts.span,
        };
        maybe_warn_osvs_arith_expr(&combined, parts.span, ctx);
        let tlist = resolve_giving_targets(parts.giving_targets, ctx);
        let (on_se, not_se) = lower_size_error(parts.size_error, ctx);
        out.push(HirStmt::AssignArith {
            targets: tlist,
            expr: combined,
            on_size_error: on_se,
            not_on_size_error: not_se,
            span: parts.span,
        });
    }
}

/// Lowers a `MULTIPLY` statement.
///
/// # Arguments
///
/// * `parts` - Borrowed `MULTIPLY` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_multiply_stmt(
    parts: &MultiplyParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (l_hir, l_cat) = lower_arith_operand_expr(parts.lhs, ctx);
    validate_arith_category(
        l_cat,
        EditedTargetPolicy::StrictNumeric,
        parts.lhs.span(),
        ctx.sink,
    );
    if parts.giving_targets.is_empty() {
        emit_inplace_arith_targets(
            parts.by_targets,
            &l_hir,
            HirBinOp::Mul,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
    } else if let Some(r_ast) = parts.rhs {
        let (r_hir, r_cat) = lower_arith_operand_expr(r_ast, ctx);
        validate_arith_category(
            r_cat,
            EditedTargetPolicy::StrictNumeric,
            r_ast.span(),
            ctx.sink,
        );
        let tlist = resolve_giving_targets(parts.giving_targets, ctx);
        let (on_se, not_se) = lower_size_error(parts.size_error, ctx);
        out.push(HirStmt::AssignArith {
            targets: tlist,
            expr: HirExpr::Binary {
                op: HirBinOp::Mul,
                lhs: Box::new(l_hir),
                rhs: Box::new(r_hir),
                span: parts.span,
            },
            on_size_error: on_se,
            not_on_size_error: not_se,
            span: parts.span,
        });
    }
}

/// Lowers a `DIVIDE` statement.
///
/// # Arguments
///
/// * `parts` - Borrowed `DIVIDE` AST parts.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_divide_stmt(parts: &DivideParts<'_>, out: &mut Vec<HirStmt>, ctx: &mut UnitLowerCtx<'_>) {
    let (l_hir, l_cat) = lower_arith_operand_expr(parts.lhs, ctx);
    validate_arith_category(
        l_cat,
        EditedTargetPolicy::StrictNumeric,
        parts.lhs.span(),
        ctx.sink,
    );
    let rem_place = parts.remainder.and_then(|rem_ref| {
        let rem_pl = resolve_place(rem_ref, ctx)?;
        validate_arith_category(
            rem_pl.effective_ty.category(),
            EditedTargetPolicy::AllowNumericEdited,
            rem_ref.span,
            ctx.sink,
        );
        Some(rem_pl)
    });
    if parts.giving_targets.is_empty() {
        if let (Some(rem_pl), [only_into]) = (rem_place, parts.into_targets)
            && let Some(q_pl) = resolve_place(&only_into.target, ctx)
        {
            validate_arith_category(
                q_pl.effective_ty.category(),
                EditedTargetPolicy::StrictNumeric,
                only_into.target.span,
                ctx.sink,
            );
            let (on_se, not_se) = lower_size_error(parts.size_error, ctx);
            out.push(HirStmt::DivideRemainder(Box::new(
                coblang_hir::HirDivideRemainderSpec {
                    dividend: HirExpr::Place(q_pl.clone()),
                    divisor: l_hir,
                    quotient: (
                        q_pl,
                        map_rounding(only_into.rounding, ctx.default_rounding, ctx.interner),
                    ),
                    remainder: rem_pl,
                    on_size_error: on_se,
                    not_on_size_error: not_se,
                    span: parts.span,
                },
            )));
            return;
        }
        emit_inplace_arith_targets(
            parts.into_targets,
            &l_hir,
            HirBinOp::Div,
            parts.size_error,
            parts.span,
            out,
            ctx,
        );
    } else if let Some(r_ast) = parts.rhs {
        let (r_hir, r_cat) = lower_arith_operand_expr(r_ast, ctx);
        validate_arith_category(
            r_cat,
            EditedTargetPolicy::StrictNumeric,
            r_ast.span(),
            ctx.sink,
        );
        let (dividend, divisor) = match parts.orientation {
            DivideOrientation::By => (l_hir, r_hir),
            DivideOrientation::Into => (r_hir, l_hir),
        };
        let tlist = resolve_giving_targets(parts.giving_targets, ctx);
        let (on_se, not_se) = lower_size_error(parts.size_error, ctx);
        if let (Some(rem_pl), [(q_pl, q_rnd)]) = (rem_place, tlist.as_slice()) {
            out.push(HirStmt::DivideRemainder(Box::new(
                coblang_hir::HirDivideRemainderSpec {
                    dividend,
                    divisor,
                    quotient: (q_pl.clone(), *q_rnd),
                    remainder: rem_pl,
                    on_size_error: on_se,
                    not_on_size_error: not_se,
                    span: parts.span,
                },
            )));
            return;
        }
        out.push(HirStmt::AssignArith {
            targets: tlist,
            expr: HirExpr::Binary {
                op: HirBinOp::Div,
                lhs: Box::new(dividend),
                rhs: Box::new(divisor),
                span: parts.span,
            },
            on_size_error: on_se,
            not_on_size_error: not_se,
            span: parts.span,
        });
    }
}

/// Emits in-place `dst = dst op rhs_expr` [`HirStmt::AssignArith`] statements for each target in `targets`.
///
/// # Arguments
///
/// * `targets` - In-place destination targets.
/// * `rhs_expr` - Right-hand operand expression.
/// * `op` - Binary operator (`Add`, `Sub`, `Mul`, `Div`).
/// * `size_error` - Size error handlers.
/// * `span` - Statement span.
/// * `out` - Output statement accumulator.
/// * `ctx` - Unit lowering context.
fn emit_inplace_arith_targets(
    targets: &[RoundedTarget],
    rhs_expr: &HirExpr,
    op: HirBinOp,
    size_error: &SizeErrorHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let has_se = !size_error.on_size_error.is_empty() || !size_error.not_on_size_error.is_empty();
    let mut resolved_targets = Vec::with_capacity(targets.len());
    for rt in targets {
        if let Some(pl) = resolve_place(&rt.target, ctx) {
            validate_arith_category(
                pl.effective_ty.category(),
                EditedTargetPolicy::StrictNumeric,
                rt.target.span,
                ctx.sink,
            );
            resolved_targets.push((
                pl,
                map_rounding(rt.rounding, ctx.default_rounding, ctx.interner),
            ));
        }
    }
    if resolved_targets.len() > 1 && has_se {
        let latch_pl = crate::m8_flow::alloc_i64_counter_place(span, ctx);
        let zero_expr = crate::m8_flow::const_int_expr("0", span, ctx);
        let one_expr = crate::m8_flow::const_int_expr("1", span, ctx);
        out.push(HirStmt::Move {
            src: zero_expr.clone(),
            dst: latch_pl.clone(),
            span,
        });
        for (pl, rnd) in resolved_targets {
            let combined = HirExpr::Binary {
                op,
                lhs: Box::new(HirExpr::Place(pl.clone())),
                rhs: Box::new(rhs_expr.clone()),
                span,
            };
            out.push(HirStmt::AssignArith {
                targets: vec![(pl, rnd)],
                expr: combined,
                on_size_error: vec![HirStmt::Move {
                    src: one_expr.clone(),
                    dst: latch_pl.clone(),
                    span,
                }],
                not_on_size_error: Vec::new(),
                span,
            });
        }
        let (on_se, not_se) = lower_size_error(size_error, ctx);
        out.push(HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Ne,
                lhs: HirExpr::Place(latch_pl),
                rhs: zero_expr,
            },
            then_body: on_se,
            else_body: not_se,
            span,
        });
        return;
    }
    for (pl, rnd) in resolved_targets {
        let combined = HirExpr::Binary {
            op,
            lhs: Box::new(HirExpr::Place(pl.clone())),
            rhs: Box::new(rhs_expr.clone()),
            span,
        };
        let (on_se, not_se) = lower_size_error(size_error, ctx);
        out.push(HirStmt::AssignArith {
            targets: vec![(pl, rnd)],
            expr: combined,
            on_size_error: on_se,
            not_on_size_error: not_se,
            span,
        });
    }
}

/// Lowers an `INITIALIZE` statement (including `WITH FILLER`, `TO VALUE`, and `REPLACING`) into [`HirStmt::Initialize`].
///
/// # Arguments
///
/// * `targets` - Initialized data references.
/// * `filler` - AST filler policy.
/// * `value_mode` - AST `TO VALUE` policy.
/// * `replacing` - Category replacement `(cat_sym, expr)` pairs.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_initialize_stmt(
    targets: &[DataRef],
    filler: InitializeFillerMode,
    value_mode: InitializeValueMode,
    replacing: &[(SymbolId, Expr)],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let resolved_targets: Vec<HirPlace> = targets
        .iter()
        .filter_map(|t| match value_mode {
            InitializeValueMode::CategoryDefault => resolve_place(t, ctx),
            InitializeValueMode::DefinedValue
            | InitializeValueMode::DefinedValueThenDefault
            | InitializeValueMode::CategoryDefinedValue(_) => resolve_place_allow_table(t, ctx),
        })
        .collect();
    let mut lowered_reps = Vec::with_capacity(replacing.len());
    for (cat_sym, rep_expr) in replacing {
        let (e_hir, _) = lower_expr_with_cat(rep_expr, ctx);
        let cat_name = ctx.interner.resolve_canonical(*cat_sym).unwrap_or("");
        if let Some(cat) = parse_init_category_name(cat_name) {
            lowered_reps.push((cat, e_hir));
        }
    }
    let hir_val_mode = match value_mode {
        InitializeValueMode::CategoryDefault => HirInitValueMode::DefaultCategory,
        InitializeValueMode::DefinedValue => HirInitValueMode::RestoreValue,
        InitializeValueMode::DefinedValueThenDefault => HirInitValueMode::RestoreValueThenDefault,
        InitializeValueMode::CategoryDefinedValue(cat_sym) => {
            let cat_name = ctx.interner.resolve_canonical(cat_sym).unwrap_or("");
            parse_init_category_name(cat_name).map_or(
                HirInitValueMode::RestoreValue,
                HirInitValueMode::RestoreCategory,
            )
        }
    };
    out.push(HirStmt::Initialize {
        targets: resolved_targets,
        filler: match filler {
            InitializeFillerMode::ExcludeFiller => HirInitFiller::ExcludeFiller,
            InitializeFillerMode::IncludeFiller => HirInitFiller::IncludeFiller,
        },
        value_mode: hir_val_mode,
        replacements: lowered_reps,
        span,
    });
}

/// Maps an `INITIALIZE ... REPLACING <category>` keyword into [`DataCategory`].
///
/// # Arguments
///
/// * `name` - Canonical uppercase category keyword.
#[must_use]
fn parse_init_category_name(name: &str) -> Option<DataCategory> {
    match name {
        "ALPHABETIC" => Some(DataCategory::Alphabetic),
        "ALPHANUMERIC" => Some(DataCategory::Alphanumeric),
        "ALPHANUMERIC-EDITED" => Some(DataCategory::AlphanumericEdited),
        "NUMERIC" => Some(DataCategory::Numeric),
        "NUMERIC-EDITED" => Some(DataCategory::NumericEdited),
        "NATIONAL" => Some(DataCategory::National),
        "NATIONAL-EDITED" => Some(DataCategory::NationalEdited),
        "UTF-8" => Some(DataCategory::Utf8),
        "BOOLEAN" | "BIT" => Some(DataCategory::BooleanBit),
        "DATA-POINTER" | "PROGRAM-POINTER" | "FUNCTION-POINTER" => Some(DataCategory::Pointer),
        "INDEX" => Some(DataCategory::Index),
        "OBJECT-REFERENCE" => Some(DataCategory::ObjectReference),
        _ => None,
    }
}

/// Desugars `MOVE CORRESPONDING src TO dst ...` into elementary `HirStmt::Move` pairs!
///
/// # Arguments
///
/// * `source` - Source group expression.
/// * `targets` - Destination group references.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_move_corresponding(
    source: &Expr,
    targets: &[DataRef],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Expr::Data(src_ref) = source else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("`MOVE CORRESPONDING` source must be a group data item"),
        ));
        return;
    };
    let Some((src_base_pl, src_grp)) = resolve_place(src_ref, ctx).and_then(|pl| {
        ctx.layout
            .items
            .get(pl.item.as_u32() as usize)
            .cloned()
            .map(|g| (pl, g))
    }) else {
        return;
    };
    let src_id = src_grp.id;
    let src_not_group = src_grp.ty.category() != DataCategory::Group || src_ref.refmod.is_some();
    if src_not_group {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(src_ref.span),
            String::from("`MOVE CORRESPONDING` source must be a group item"),
        ));
    }

    for dst_ref in targets {
        let Some((dst_base_pl, dst_grp)) = resolve_place(dst_ref, ctx).and_then(|pl| {
            ctx.layout
                .items
                .get(pl.item.as_u32() as usize)
                .cloned()
                .map(|g| (pl, g))
        }) else {
            continue;
        };
        let dst_id = dst_grp.id;
        if dst_grp.ty.category() != DataCategory::Group || dst_ref.refmod.is_some() {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dst_ref.span),
                String::from("`MOVE CORRESPONDING` destination must be a group item"),
            ));
            continue;
        }
        if src_not_group {
            continue;
        }
        let before_len = out.len();
        emit_matching_children_moves(
            (src_id, &src_base_pl.subscripts, src_base_pl.check_mask),
            (dst_id, &dst_base_pl.subscripts, dst_base_pl.check_mask),
            span,
            out,
            ctx.layout,
        );
        if out.len() == before_len {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(span),
                String::from("no CORRESPONDING items found"),
            ));
        }
    }
}

/// Returns `true` if `cat` is eligible to participate in `MOVE CORRESPONDING` when at least one side is elementary.
///
/// # Arguments
///
/// * `cat` - Candidate [`DataCategory`].
#[must_use]
const fn is_move_corr_eligible_category(cat: DataCategory) -> bool {
    !matches!(
        cat,
        DataCategory::Index | DataCategory::Pointer | DataCategory::ObjectReference
    )
}

/// Builds a [`HirPlace`] for a `CORRESPONDING` descendant inheriting enclosing group subscripts and check flags.
///
/// # Arguments
///
/// * `item` - Matched descendant [`HirDataItem`].
/// * `base_subs` - Enclosing group `(expr, stride)` subscripts.
/// * `base_mask` - Enclosing group [`ExceptionCheckMask`].
/// * `span` - Originating statement span.
#[must_use]
fn corr_descendant_place(
    item: &HirDataItem,
    base_subs: &[(HirExpr, u32)],
    base_mask: ExceptionCheckMask,
    span: SourceSpan,
) -> HirPlace {
    HirPlace {
        item: item.id,
        static_offset: item.byte_offset,
        subscripts: base_subs.to_vec(),
        refmod: None,
        effective_ty: item.ty.clone(),
        check_mask: base_mask.union(ExceptionCheckMask::STATIC_PIC_L_LEN),
        span,
    }
}

/// Recursively emits `HirStmt::Move` for matching named subordinate children of `src_grp` and `dst_grp`.
///
/// # Arguments
///
/// * `src_grp` - `(src_grp_id, src_base_subs, src_mask)` tuple.
/// * `dst_grp` - `(dst_grp_id, dst_base_subs, dst_mask)` tuple.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `layout` - Solved Data Division layout.
fn emit_matching_children_moves(
    src_grp: (DataItemId, &[(HirExpr, u32)], ExceptionCheckMask),
    dst_grp: (DataItemId, &[(HirExpr, u32)], ExceptionCheckMask),
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    layout: &SolvedDataLayout,
) {
    let (src_grp_id, src_subs, src_mask) = src_grp;
    let (dst_grp_id, dst_subs, dst_mask) = dst_grp;
    layout
        .items
        .get(src_grp_id.as_u32() as usize)
        .zip(layout.items.get(dst_grp_id.as_u32() as usize))
        .into_iter()
        .for_each(|(sg, dg)| {
            for sc in sg
                .children
                .iter()
                .filter_map(|&id| layout.items.get(id.as_u32() as usize))
            {
                let Some(s_name) = sc.name else {
                    continue;
                };
                if sc.redefines.is_some() || sc.dimensions.len() > src_subs.len() {
                    continue;
                }
                for dc in dg
                    .children
                    .iter()
                    .filter_map(|&id| layout.items.get(id.as_u32() as usize))
                {
                    if dc.name != Some(s_name)
                        || dc.redefines.is_some()
                        || dc.dimensions.len() > dst_subs.len()
                    {
                        continue;
                    }
                    let s_cat = sc.ty.category();
                    let d_cat = dc.ty.category();
                    if s_cat == DataCategory::Group && d_cat == DataCategory::Group {
                        emit_matching_children_moves(
                            (sc.id, src_subs, src_mask),
                            (dc.id, dst_subs, dst_mask),
                            span,
                            out,
                            layout,
                        );
                    } else if is_move_corr_eligible_category(s_cat)
                        && is_move_corr_eligible_category(d_cat)
                    {
                        let src_pl = corr_descendant_place(sc, src_subs, src_mask, span);
                        let dst_pl = corr_descendant_place(dc, dst_subs, dst_mask, span);
                        out.push(HirStmt::Move {
                            src: HirExpr::Place(src_pl),
                            dst: dst_pl,
                            span,
                        });
                    }
                }
            }
        });
}

/// Recursively collects matching numeric leaf `(src_place, dst_place, rounding)` triples for `ADD`/`SUBTRACT CORRESPONDING`.
///
/// # Arguments
///
/// * `src_grp` - `(src_grp_id, src_base_subs, src_mask)` tuple.
/// * `dst_grp` - `(dst_grp_id, dst_base_subs, dst_mask, rounding)` tuple.
/// * `span` - Statement span.
/// * `pairs` - Output accumulator of `(src_place, dst_place, rounding)`.
/// * `layout` - Solved Data Division layout.
fn collect_matching_arith_corr_pairs(
    src_grp: (DataItemId, &[(HirExpr, u32)], ExceptionCheckMask),
    dst_grp: (
        DataItemId,
        &[(HirExpr, u32)],
        ExceptionCheckMask,
        HirRounding,
    ),
    span: SourceSpan,
    pairs: &mut Vec<(HirPlace, HirPlace, HirRounding)>,
    layout: &SolvedDataLayout,
) {
    let (src_grp_id, src_subs, src_mask) = src_grp;
    let (dst_grp_id, dst_subs, dst_mask, rnd) = dst_grp;
    layout
        .items
        .get(src_grp_id.as_u32() as usize)
        .zip(layout.items.get(dst_grp_id.as_u32() as usize))
        .into_iter()
        .for_each(|(sg, dg)| {
            for sc in sg
                .children
                .iter()
                .filter_map(|&id| layout.items.get(id.as_u32() as usize))
            {
                let Some(s_name) = sc.name else {
                    continue;
                };
                if sc.redefines.is_some() || sc.dimensions.len() > src_subs.len() {
                    continue;
                }
                for dc in dg
                    .children
                    .iter()
                    .filter_map(|&id| layout.items.get(id.as_u32() as usize))
                {
                    if dc.name != Some(s_name)
                        || dc.redefines.is_some()
                        || dc.dimensions.len() > dst_subs.len()
                    {
                        continue;
                    }
                    let s_cat = sc.ty.category();
                    let d_cat = dc.ty.category();
                    if s_cat == DataCategory::Group && d_cat == DataCategory::Group {
                        collect_matching_arith_corr_pairs(
                            (sc.id, src_subs, src_mask),
                            (dc.id, dst_subs, dst_mask, rnd),
                            span,
                            pairs,
                            layout,
                        );
                    } else if s_cat == DataCategory::Numeric && d_cat == DataCategory::Numeric {
                        let sp_pl = corr_descendant_place(sc, src_subs, src_mask, span);
                        let dp_pl = corr_descendant_place(dc, dst_subs, dst_mask, span);
                        pairs.push((sp_pl, dp_pl, rnd));
                    }
                }
            }
        });
}

/// Desugars `ADD/SUBTRACT CORRESPONDING` into elementary `HirStmt::AssignArith` operations with ANSI-85 `ON SIZE ERROR` latching!
///
/// # Arguments
///
/// * `sources` - Source group operand list.
/// * `targets` - Destination rounded group targets.
/// * `op` - `Add` or `Sub`.
/// * `size_error` - `ON SIZE ERROR` / `NOT ON SIZE ERROR` handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
fn lower_arith_corresponding(
    sources: &[Expr],
    targets: &[RoundedTarget],
    op: HirBinOp,
    size_error: &SizeErrorHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut pairs = Vec::new();
    let mut resolved_srcs = Vec::new();
    for src_expr in sources {
        if let Expr::Data(src_ref) = src_expr
            && let Some(src_pl) = resolve_place(src_ref, ctx)
        {
            resolved_srcs.push(src_pl);
        }
    }
    for rt in targets {
        let Some(dst_pl) = resolve_place(&rt.target, ctx) else {
            continue;
        };
        let rnd = map_rounding(rt.rounding, ctx.default_rounding, ctx.interner);
        for src_pl in &resolved_srcs {
            collect_matching_arith_corr_pairs(
                (src_pl.item, &src_pl.subscripts, src_pl.check_mask),
                (dst_pl.item, &dst_pl.subscripts, dst_pl.check_mask, rnd),
                span,
                &mut pairs,
                ctx.layout,
            );
        }
    }
    if pairs.is_empty() {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Obsolete,
            Some(span),
            String::from("no CORRESPONDING items found"),
        ));
        return;
    }
    let has_se = !size_error.on_size_error.is_empty() || !size_error.not_on_size_error.is_empty();
    if pairs.len() > 1 && has_se {
        let latch_pl = crate::m8_flow::alloc_i64_counter_place(span, ctx);
        let zero_expr = crate::m8_flow::const_int_expr("0", span, ctx);
        let one_expr = crate::m8_flow::const_int_expr("1", span, ctx);
        out.push(HirStmt::Move {
            src: zero_expr.clone(),
            dst: latch_pl.clone(),
            span,
        });
        for (sp_pl, dp_pl, rnd) in pairs {
            out.push(HirStmt::AssignArith {
                targets: vec![(dp_pl.clone(), rnd)],
                expr: HirExpr::Binary {
                    op,
                    lhs: Box::new(HirExpr::Place(dp_pl)),
                    rhs: Box::new(HirExpr::Place(sp_pl)),
                    span,
                },
                on_size_error: vec![HirStmt::Move {
                    src: one_expr.clone(),
                    dst: latch_pl.clone(),
                    span,
                }],
                not_on_size_error: Vec::new(),
                span,
            });
        }
        let (on_se, not_se) = lower_size_error(size_error, ctx);
        out.push(HirStmt::If {
            cond: HirCondition::Compare {
                op: HirRelOp::Ne,
                lhs: HirExpr::Place(latch_pl),
                rhs: zero_expr,
            },
            then_body: on_se,
            else_body: not_se,
            span,
        });
        return;
    }
    for (sp_pl, dp_pl, rnd) in pairs {
        let (on_se, not_se) = lower_size_error(size_error, ctx);
        out.push(HirStmt::AssignArith {
            targets: vec![(dp_pl.clone(), rnd)],
            expr: HirExpr::Binary {
                op,
                lhs: Box::new(HirExpr::Place(dp_pl)),
                rhs: Box::new(HirExpr::Place(sp_pl)),
                span,
            },
            on_size_error: on_se,
            not_on_size_error: not_se,
            span,
        });
    }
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

/// Lowers an AST literal [`ValueAtom`] into `(HirExpr, DataCategory)`.
///
/// # Arguments
///
/// * `atom` - Literal atom.
/// * `span` - Literal span.
/// * `ctx` - Unit lowering context.
fn lower_literal_expr(
    atom: &ValueAtom,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    if let ValueAtom::String {
        bytes,
        prefix:
            prefix @ (coblang_syntax::StringPrefix::BitB | coblang_syntax::StringPrefix::BitHexBX),
    } = atom
    {
        let bits = unpack_bit_literal_chars(bytes, *prefix, span);
        return (
            HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
                coblang_hir::HirBitExpr::Literal { bits, span },
            )))),
            DataCategory::BooleanBit,
        );
    }
    let cat = match atom {
        ValueAtom::Integer(_)
        | ValueAtom::Decimal { .. }
        | ValueAtom::Float(_)
        | ValueAtom::Figurative(FigurativeValue::Zero) => DataCategory::Numeric,
        ValueAtom::String { prefix, .. } => match prefix {
            coblang_syntax::StringPrefix::NationalN
            | coblang_syntax::StringPrefix::NationalHexNX => DataCategory::National,
            coblang_syntax::StringPrefix::Utf8U | coblang_syntax::StringPrefix::Utf8HexUX => {
                DataCategory::Utf8
            }
            _ => DataCategory::Alphanumeric,
        },
        ValueAtom::Figurative(_) => DataCategory::Alphanumeric,
        ValueAtom::Identifier(sym) => {
            if let Some(ResolvedSymbol::Constant(c)) =
                ctx.symtab
                    .resolve_symbol(ctx.scope, *sym, &[], span, ctx.interner, ctx.sink)
            {
                let c_cat = crate::m17_charset::const_value_category(&c);
                return (HirExpr::Const { value: c, span }, c_cat);
            }
            DataCategory::Alphanumeric
        }
    };
    let value = crate::m17_charset::atom_to_hir_const_m17(atom, ctx.scope, ctx.symtab, ctx.dialect)
        .unwrap_or(HirConstValue::Figurative(HirFigurative::Zero));
    (HirExpr::Const { value, span }, cat)
}

/// Lowers an `Expr::Data` reference (constant `78` vs addressable `HirPlace`).
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `ctx` - Unit lowering context.
fn lower_data_expr(dref: &DataRef, ctx: &mut UnitLowerCtx<'_>) -> (HirExpr, DataCategory) {
    if let Some(oo_pair) = crate::m20_xml_json_oo::try_lower_self_or_super_data(dref, ctx) {
        return oo_pair;
    }
    if let Some(ResolvedSymbol::Constant(c)) = lookup_constant_silent(dref, ctx) {
        let cat = crate::m17_charset::const_value_category(&c);
        return (
            HirExpr::Const {
                value: c,
                span: dref.span,
            },
            cat,
        );
    }
    if dref.name.qualifiers.is_empty()
        && dref.subscripts.is_empty()
        && dref.refmod.is_none()
        && dref.modifier == DataRefModifier::LengthOf
        && !has_data_symbol_silent(dref.name.base, ctx)
        && let Some(&td_sz) = ctx.layout.typedef_sizes.get(&dref.name.base)
    {
        let fallback_one = ctx.builtins.get("1");
        let sz_sym = ctx
            .interner
            .intern(&td_sz.to_string())
            .unwrap_or(fallback_one);
        return (
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: sz_sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span: dref.span,
            },
            DataCategory::Numeric,
        );
    }
    if dref.name.qualifiers.is_empty()
        && dref.subscripts.is_empty()
        && dref.modifier == DataRefModifier::Plain
        && !has_data_symbol_silent(dref.name.base, ctx)
        && crate::intrinsics::is_bare_repository_function(dref.name.base, ctx)
    {
        return crate::intrinsics::lower_m12_function_call(
            dref.name.base,
            coblang_syntax::ast::FunctionCallSyntax::BareRepository,
            &[],
            dref.refmod.as_ref(),
            dref.span,
            ctx,
        );
    }
    if let Some(pl) = resolve_place(dref, ctx) {
        match dref.modifier {
            DataRefModifier::AddressOf => (HirExpr::AddressOf(pl), DataCategory::Pointer),
            DataRefModifier::LengthOf => lower_length_of_place_expr(pl, dref.span, ctx),
            DataRefModifier::Plain => {
                let mut cat = pl.effective_ty.category();
                if cat == DataCategory::NumericEdited
                    && ctx
                        .layout
                        .report_entry_items
                        .values()
                        .any(|&id| id == pl.item)
                {
                    cat = DataCategory::Numeric;
                }
                (HirExpr::Place(pl), cat)
            }
        }
    } else {
        (
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: ctx.builtins.get("0"),
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span: dref.span,
            },
            DataCategory::Numeric,
        )
    }
}

/// Lowers a resolved `LENGTH OF <place>` expression, folding static non-linkage sizes to constants.
///
/// # Arguments
///
/// * `pl` - Resolved [`HirPlace`].
/// * `span` - Source span of the `LENGTH OF` reference.
/// * `ctx` - Unit lowering context.
fn lower_length_of_place_expr(
    pl: HirPlace,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    let item_opt = ctx.layout.items.get(pl.item.as_u32() as usize);
    let is_non_linkage =
        item_opt.is_some_and(|it| it.section != coblang_hir::HirStorageSection::Linkage);
    let is_acu = ctx.dialect.base_dialect == coblang_common::Dialect::Acu;
    if is_non_linkage
        && pl.refmod.is_none()
        && pl
            .subscripts
            .iter()
            .all(|(e, _)| matches!(e, HirExpr::Const { .. }))
        && !ctx.layout.pic_l_depending.contains_key(&pl.item)
        && (is_acu
            || !matches!(
                pl.effective_ty,
                coblang_hir::HirType::Group {
                    odo_presence: coblang_hir::DynamicOdoPresence::HasDynamicOdo,
                    ..
                }
            ))
    {
        let elem_sz = pl
            .effective_ty
            .static_byte_size_for_target(ctx.dialect.pointer_width);
        let byte_sz = if is_acu && pl.subscripts.is_empty() {
            item_opt.map_or(elem_sz, |it| it.total_byte_size.max(elem_sz))
        } else {
            elem_sz
        };
        let txt = if is_acu {
            format!("{byte_sz:010}")
        } else {
            byte_sz.to_string()
        };
        let sym = ctx.interner.intern(&txt).unwrap_or(ctx.builtins.zero);
        (
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span,
            },
            DataCategory::Numeric,
        )
    } else {
        let mut static_pl = pl;
        static_pl.check_mask = static_pl
            .check_mask
            .union(ExceptionCheckMask::STATIC_PIC_L_LEN);
        (HirExpr::LengthOf(static_pl), DataCategory::Numeric)
    }
}

/// Lowers a binary arithmetic or `&` concatenation expression.
///
/// # Arguments
///
/// * `op` - AST binary operator.
/// * `lhs` - Left operand.
/// * `rhs` - Right operand.
/// * `span` - Expression span.
/// * `ctx` - Unit lowering context.
fn lower_binary_expr(
    op: BinaryOp,
    lhs: &Expr,
    rhs: &Expr,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    if op == BinaryOp::Div {
        crate::typecheck::validate_divide_by_zero_constant(
            rhs,
            ctx.scope,
            ctx.symtab,
            span,
            ctx.interner,
            ctx.sink,
        );
    } else if op == BinaryOp::Pow {
        crate::typecheck::validate_pow_zero_constant(
            lhs,
            rhs,
            ctx.scope,
            ctx.symtab,
            span,
            ctx.interner,
            ctx.sink,
        );
    }
    if matches!(op, BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor)
        && let Some(bit_res) = try_lower_iso_bit_binary(op, lhs, rhs, span, ctx)
    {
        return bit_res;
    }
    let (l_hir, l_cat) = if op == BinaryOp::Concat {
        lower_expr_with_cat(lhs, ctx)
    } else {
        lower_arith_operand_expr(lhs, ctx)
    };
    let (r_hir, r_cat) = if op == BinaryOp::Concat {
        lower_expr_with_cat(rhs, ctx)
    } else {
        lower_arith_operand_expr(rhs, ctx)
    };
    if op != BinaryOp::Concat {
        reject_strong_typedef_arith_operands(&l_hir, lhs.span(), &r_hir, rhs.span(), ctx);
    }
    let hir_op = map_ast_bin_op(op);
    if hir_op == HirBinOp::Concat {
        return lower_concat_hir_expr(l_hir, r_hir, span);
    }
    if l_cat != DataCategory::Index {
        validate_arith_category(
            l_cat,
            EditedTargetPolicy::StrictNumeric,
            lhs.span(),
            ctx.sink,
        );
    }
    if r_cat != DataCategory::Index {
        validate_arith_category(
            r_cat,
            EditedTargetPolicy::StrictNumeric,
            rhs.span(),
            ctx.sink,
        );
    }
    (
        HirExpr::Binary {
            op: hir_op,
            lhs: Box::new(l_hir),
            rhs: Box::new(r_hir),
            span,
        },
        DataCategory::Numeric,
    )
}

/// Maps a syntax [`BinaryOp`] directly to its [`HirBinOp`] counterpart.
///
/// # Arguments
///
/// * `op` - AST binary operator.
#[must_use]
const fn map_ast_bin_op(op: BinaryOp) -> HirBinOp {
    match op {
        BinaryOp::Add => HirBinOp::Add,
        BinaryOp::Sub => HirBinOp::Sub,
        BinaryOp::Mul => HirBinOp::Mul,
        BinaryOp::Div => HirBinOp::Div,
        BinaryOp::Pow => HirBinOp::Pow,
        BinaryOp::Concat => HirBinOp::Concat,
        BinaryOp::BitAnd => HirBinOp::BitAnd,
        BinaryOp::BitOr => HirBinOp::BitOr,
        BinaryOp::BitXor => HirBinOp::BitXor,
        BinaryOp::BitShiftLeft => HirBinOp::BitShiftLeft,
        BinaryOp::BitShiftRight => HirBinOp::BitShiftRight,
        BinaryOp::BitRotateLeft => HirBinOp::BitRotateLeft,
        BinaryOp::BitRotateRight => HirBinOp::BitRotateRight,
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

/// Resolves a [`DataRef`] into a [`HirPlace`] under an explicit [`SubscriptArityPolicy`].
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `arity_policy` - Policy governing unsubscripted table items.
/// * `ctx` - Unit lowering context.
fn resolve_place_with_policy(
    dref: &DataRef,
    arity_policy: SubscriptArityPolicy,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirPlace> {
    if ctx.interner.resolve_canonical(dref.name.base).ok() == Some("__INVALID_RESERVED_TARGET") {
        return None;
    }
    let res = ctx.symtab.resolve_symbol(
        ctx.scope,
        dref.name.base,
        &dref.name.qualifiers,
        dref.span,
        ctx.interner,
        ctx.sink,
    )?;
    let ResolvedSymbol::DataItem(item_id) = res else {
        if let Some(rm) = &dref.refmod {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(rm.span),
                String::from("condition-name or file cannot be reference modified"),
            ));
        }
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            String::from("expected addressable data item, found condition-name or file"),
        ));
        return None;
    };
    ctx.layout
        .items
        .get(item_id.as_u32() as usize)
        .cloned()
        .map(|item| build_resolved_item_place(dref, item_id, &item, arity_policy, ctx))
}

/// Constructs a validated [`HirPlace`] for a resolved [`HirDataItem`].
///
/// # Arguments
///
/// * `dref` - AST data reference.
/// * `item_id` - Resolved [`DataItemId`].
/// * `item` - Cloned [`HirDataItem`] layout metadata.
/// * `arity_policy` - Policy governing unsubscripted table items.
/// * `ctx` - Unit lowering context.
fn build_resolved_item_place(
    dref: &DataRef,
    item_id: DataItemId,
    item: &HirDataItem,
    arity_policy: SubscriptArityPolicy,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirPlace {
    ctx.referenced_items.insert(item_id);
    let sub_relax = match ctx.dialect.explicit_relax_syntax {
        coblang_diag::ExplicitSyntaxRelaxation::DefaultStandard => {
            coblang_diag::RelaxedSyntaxMode::Strict
        }
        coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed => {
            coblang_diag::RelaxedSyntaxMode::Relaxed
        }
    };
    let length_bounds = if ctx.layout.dynamic_length_items.contains(&item.id) {
        ItemLengthBounds::DynamicAnyLength
    } else if ctx.dialect.ref_mod_group_bounds()
        && item.parent.is_some()
        && !matches!(
            item.ty,
            coblang_hir::HirType::National { .. } | coblang_hir::HirType::NationalEdited { .. }
        )
    {
        ItemLengthBounds::StaticGroupRemaining(compute_group_remaining_bytes(
            item,
            &ctx.layout.items,
        ))
    } else {
        ItemLengthBounds::Static
    };
    let rm_opts = RefModCheckOptions {
        elem_policy: ElementaryRefModPolicy::AllowComputational,
        length_bounds,
        folding: ctx.dialect.constant_folding,
        const_env: Some((ctx.scope, ctx.symtab)),
    };
    let effective_ty = validate_place_subscripts_and_refmod(
        dref,
        item,
        arity_policy,
        sub_relax,
        &rm_opts,
        ctx.interner,
        ctx.sink,
    );
    let mut subscripts: Vec<(HirExpr, u32)> = dref
        .subscripts
        .iter()
        .enumerate()
        .map(|(i, sub)| {
            let stride = item.dimensions.get(i).map_or(1, |d| d.element_byte_stride);
            (lower_single_subscript_item(sub, ctx), stride)
        })
        .collect();

    if arity_policy == SubscriptArityPolicy::RequireAllSubscripts
        && sub_relax == coblang_diag::RelaxedSyntaxMode::Relaxed
        && subscripts.len() < item.dimensions.len()
    {
        pad_relaxed_missing_subscripts(
            &mut subscripts,
            &item.dimensions,
            ctx.builtins.get("1"),
            dref.span,
        );
    }

    let refmod = dref.refmod.as_ref().map(|rm| HirRefMod {
        offset: Box::new(lower_expr_with_cat(&rm.offset, ctx).0),
        length: rm
            .length
            .as_ref()
            .map(|l| Box::new(lower_expr_with_cat(l, ctx).0)),
    });

    let check_mask = crate::m9_tables::compute_active_check_mask(
        dref.span,
        ctx.dialect.bounds_checks,
        ctx.turn_directives,
    );
    let place_span = if refmod.is_some() {
        ctx.turn_directives
            .iter()
            .rev()
            .find(|d| {
                d.span.file_id == dref.span.file_id
                    && d.span.start <= dref.span.start
                    && dref.span.start.as_u32() - d.span.start.as_u32() <= 80
                    && d.state == coblang_pp::TurnCheckingState::Disabled
                    && d.exception_names.iter().any(|n| n == "REF-MOD-ZERO-LENGTH")
            })
            .map_or(dref.span, |d| d.span)
    } else {
        dref.span
    };
    HirPlace {
        item: item_id,
        static_offset: item.byte_offset,
        subscripts,
        refmod,
        effective_ty,
        check_mask,
        span: place_span,
    }
}

/// Lowers a single [`SubscriptItem`] (`Expr` or `ALL`) and validates integer/index category.
///
/// # Arguments
///
/// * `sub` - Parsed [`SubscriptItem`].
/// * `ctx` - Unit lowering context.
fn lower_single_subscript_item(sub: &SubscriptItem, ctx: &mut UnitLowerCtx<'_>) -> HirExpr {
    match sub {
        SubscriptItem::Expr(e) => {
            let (sub_expr, sub_cat) = lower_expr_with_cat(e, ctx);
            if !matches!(sub_cat, DataCategory::Numeric | DataCategory::Index) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(e.span()),
                    format!("subscript must be a numeric integer or index, found `{sub_cat:?}`"),
                ));
            }
            sub_expr
        }
        SubscriptItem::AllWildcard(sp) => HirExpr::Const {
            value: HirConstValue::Decimal {
                text: ctx.builtins.get("1"),
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            },
            span: *sp,
        },
    }
}

/// Pads omitted trailing subscripts with index `1` when relaxed subscript arity is active.
///
/// # Arguments
///
/// * `subscripts` - Mutable lowered `(expr, stride)` subscript list.
/// * `dims` - Declared [`coblang_hir::HirOccursDim`] table dimensions.
/// * `one_sym` - Interned `"1"` constant symbol.
/// * `span` - Reference [`SourceSpan`].
fn pad_relaxed_missing_subscripts(
    subscripts: &mut Vec<(HirExpr, u32)>,
    dims: &[coblang_hir::HirOccursDim],
    one_sym: SymbolId,
    span: SourceSpan,
) {
    for dim in dims.iter().skip(subscripts.len()) {
        subscripts.push((
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: one_sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span,
            },
            dim.element_byte_stride,
        ));
    }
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

/// Recursively expands an ANSI-85 abbreviated relation [`AbbrevRhs`] (disambiguating `88` condition-names!).
///
/// # Arguments
///
/// * `subject` - Inherited left-hand subject expression.
/// * `inherited_op` - Mutable active relational operator.
/// * `rhs` - Abbreviated right-hand tree.
/// * `ctx` - Unit lowering context.
fn expand_abbrev_rhs(
    subject: &HirExpr,
    inherited_op: &mut HirRelOp,
    rhs: &AbbrevRhs,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirCondition {
    match rhs {
        AbbrevRhs::Leaf {
            negated,
            op,
            object,
            ..
        } => {
            if op.is_none()
                && let Expr::Data(dref) = object
                && is_condition_symbol_silent(dref, ctx)
            {
                let c88 = expand_condition_ref(dref, ctx);
                return apply_polarity(c88, *negated);
            }
            if let Some(explicit_op) = op {
                *inherited_op = map_rel_op(*explicit_op);
            }
            let (obj_h, _) = lower_expr_with_cat(object, ctx);
            maybe_warn_osvs_arith_expr(&obj_h, object.span(), ctx);
            let (norm_lhs, norm_rhs) =
                normalize_bit_relation_operands(subject, obj_h, object.span(), ctx.interner);
            let cmp = HirCondition::Compare {
                op: *inherited_op,
                lhs: norm_lhs,
                rhs: norm_rhs,
            };
            apply_polarity(cmp, *negated)
        }
        AbbrevRhs::Binary { logic, lhs, rhs } => {
            let l = expand_abbrev_rhs(subject, inherited_op, lhs, ctx);
            let r = expand_abbrev_rhs(subject, inherited_op, rhs, ctx);
            match logic {
                AbbrevLogicOp::And => HirCondition::And(Box::new(l), Box::new(r)),
                AbbrevLogicOp::Xor => HirCondition::Xor(Box::new(l), Box::new(r)),
                AbbrevLogicOp::Or => HirCondition::Or(Box::new(l), Box::new(r)),
            }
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

/// Attempts to coerce `expr` into a [`coblang_hir::HirBitExpr`] for ISO-2002 bit-string algebra.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
/// * `span` - Fallback [`SourceSpan`].
/// * `interner` - Shared [`SymbolInterner`].
fn coerce_to_hir_bit_expr(
    expr: HirExpr,
    span: SourceSpan,
    interner: &SymbolInterner,
) -> Option<coblang_hir::HirBitExpr> {
    match expr {
        HirExpr::M20(m) => match *m {
            coblang_hir::HirM20Expr::Bit(b) => Some(*b),
            _ => None,
        },
        HirExpr::Place(pl) if matches!(pl.effective_ty, coblang_hir::HirType::Bit { .. }) => {
            Some(coblang_hir::HirBitExpr::Place(Box::new(pl)))
        }
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span: c_sp,
        } => Some(coblang_hir::HirBitExpr::Literal {
            bits: vec![b'0'],
            span: c_sp,
        }),
        HirExpr::Const {
            value:
                HirConstValue::Decimal {
                    text,
                    scale,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
            span: c_sp,
        } if scale.get() == 0
            && interner
                .resolve_original(text)
                .is_ok_and(|s| matches!(s.trim(), "0" | "1")) =>
        {
            let bit_ch = if interner.resolve_original(text).ok() == Some("1") {
                b'1'
            } else {
                b'0'
            };
            Some(coblang_hir::HirBitExpr::Literal {
                bits: vec![bit_ch],
                span: c_sp,
            })
        }
        _ => {
            let _ignored = core::hint::black_box(&(span));
            None
        }
    }
}

/// Lowers `B-AND`, `B-OR`, or `B-XOR` to [`coblang_hir::HirM20Expr::Bit`] when either operand has [`DataCategory::BooleanBit`].
///
/// # Arguments
///
/// * `op` - Binary bitwise AST operator.
/// * `lhs` - Left AST operand.
/// * `rhs` - Right AST operand.
/// * `span` - Expression span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn try_lower_iso_bit_binary(
    op: BinaryOp,
    lhs: &Expr,
    rhs: &Expr,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(HirExpr, DataCategory)> {
    let l_is_bit = expr_is_boolean_bit_silent(lhs, ctx);
    let r_is_bit = expr_is_boolean_bit_silent(rhs, ctx);
    if !l_is_bit && !r_is_bit {
        return None;
    }
    let (l_hir, _) = lower_expr_with_cat(lhs, ctx);
    let (r_hir, _) = lower_expr_with_cat(rhs, ctx);
    let l_bit = coerce_to_hir_bit_expr(l_hir, lhs.span(), ctx.interner)?;
    let r_bit = coerce_to_hir_bit_expr(r_hir, rhs.span(), ctx.interner)?;
    let bit_op = match op {
        BinaryOp::BitAnd => coblang_hir::HirBitBinOp::And,
        BinaryOp::BitOr => coblang_hir::HirBitBinOp::Or,
        _ => coblang_hir::HirBitBinOp::Xor,
    };
    Some((
        HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
            coblang_hir::HirBitExpr::Binary {
                op: bit_op,
                lhs: Box::new(l_bit),
                rhs: Box::new(r_bit),
                span,
            },
        )))),
        DataCategory::BooleanBit,
    ))
}

/// Checks without emitting diagnostics whether `expr` evaluates to [`DataCategory::BooleanBit`].
///
/// # Arguments
///
/// * `expr` - Candidate AST [`Expr`].
/// * `ctx` - Shared [`UnitLowerCtx`].
#[must_use]
fn expr_is_boolean_bit_silent(expr: &Expr, ctx: &UnitLowerCtx<'_>) -> bool {
    match expr {
        Expr::Literal {
            atom:
                ValueAtom::String {
                    prefix:
                        coblang_syntax::StringPrefix::BitB | coblang_syntax::StringPrefix::BitHexBX,
                    ..
                },
            ..
        } => true,
        Expr::Data(dref) => ctx
            .symtab
            .resolve_symbol_silent(ctx.scope, dref.name.base, &dref.name.qualifiers)
            .is_some_and(|res| match res {
                ResolvedSymbol::DataItem(id) => ctx
                    .layout
                    .items
                    .get(id.as_u32() as usize)
                    .is_some_and(|it| matches!(it.ty, coblang_hir::HirType::Bit { .. })),
                _ => false,
            }),
        Expr::Unary {
            op: UnaryOp::BitNot,
            operand,
            ..
        } => expr_is_boolean_bit_silent(operand, ctx),
        Expr::Binary {
            op: BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor,
            lhs,
            rhs,
            ..
        } => expr_is_boolean_bit_silent(lhs, ctx) || expr_is_boolean_bit_silent(rhs, ctx),
        _ => false,
    }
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

/// Checks without emitting diagnostics if `sym` resolves to any `DataItem`, `ConditionName`, or `Constant` in scope.
///
/// # Arguments
///
/// * `sym` - Candidate identifier symbol.
/// * `ctx` - Unit lowering context.
#[must_use]
fn has_data_symbol_silent(sym: SymbolId, ctx: &UnitLowerCtx<'_>) -> bool {
    let mut cur = Some(ctx.scope);
    while let Some(sc) = cur.and_then(|s| ctx.symtab.scope(s)) {
        if let Some(list) = sc.by_name.get(&sym)
            && list.iter().any(|c| {
                matches!(
                    c.target,
                    ResolvedSymbol::DataItem(_)
                        | ResolvedSymbol::Condition88 { .. }
                        | ResolvedSymbol::Constant(_)
                )
            })
        {
            return true;
        }
        cur = sc.parent_scope;
    }
    false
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

/// Computes remaining byte length from `item.byte_offset` to the end of its enclosing `01` root record (`run_refmod/0012`).
///
/// # Arguments
///
/// * `item` - Subordinate [`HirDataItem`].
/// * `items` - Unit [`HirDataItem`] layout slice.
#[must_use]
fn compute_group_remaining_bytes(item: &HirDataItem, items: &[HirDataItem]) -> u32 {
    let mut root = item;
    for _ in 0..items.len() {
        let Some(p) = root.parent.and_then(|pid| items.get(pid.as_u32() as usize)) else {
            break;
        };
        root = p;
    }
    root.total_byte_size
        .saturating_sub(item.byte_offset.as_u32())
        .max(item.ty.static_byte_size())
}

/// Lowers an arithmetic operand expression, coercing HP3000 `%octal` literals to unsigned integer decimals (`run_extensions/0004`).
///
/// # Arguments
///
/// * `expr` - AST arithmetic operand expression.
/// * `ctx` - Unit lowering context.
fn lower_arith_operand_expr(expr: &Expr, ctx: &mut UnitLowerCtx<'_>) -> (HirExpr, DataCategory) {
    if let Expr::Literal {
        atom:
            ValueAtom::String {
                bytes,
                prefix: coblang_syntax::StringPrefix::HpOctal,
            },
        span,
    } = expr
    {
        let num = crate::m17_charset::hp_octal_bytes_to_u128(bytes);
        let sym = ctx
            .interner
            .intern(&num.to_string())
            .unwrap_or(ctx.builtins.zero);
        return (
            HirExpr::Const {
                value: HirConstValue::Decimal {
                    text: sym,
                    scale: ScaleFactor::ZERO,
                    sign: HirDecimalSign::UnsignedOrEmbedded,
                },
                span: *span,
            },
            DataCategory::Numeric,
        );
    }
    lower_expr_with_cat(expr, ctx)
}

/// Left-folds a slice of arithmetic source expressions with `op` after validating numeric categories.
///
/// # Arguments
///
/// * `operands` - Slice of AST arithmetic source operand expressions.
/// * `op` - Binary HIR arithmetic operator used to combine adjacent operands.
/// * `span` - Enclosing statement [`SourceSpan`] attached to synthesized binary/fallback nodes.
/// * `ctx` - Active compilation-unit HIR lowering context.
fn fold_arith_operands(
    operands: &[Expr],
    op: HirBinOp,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirExpr {
    let mut acc: Option<HirExpr> = None;
    for e in operands {
        let (h, cat) = lower_arith_operand_expr(e, ctx);
        validate_arith_category(cat, EditedTargetPolicy::StrictNumeric, e.span(), ctx.sink);
        acc = Some(match acc {
            None => h,
            Some(prev) => HirExpr::Binary {
                op,
                lhs: Box::new(prev),
                rhs: Box::new(h),
                span,
            },
        });
    }
    acc.unwrap_or_else(|| HirExpr::Const {
        value: HirConstValue::Decimal {
            text: ctx.builtins.get("0"),
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        },
        span,
    })
}

/// Resolves `GIVING` / `COMPUTE` rounded destinations (allowing `NumericEdited`).
///
/// # Arguments
///
/// * `targets` - AST rounded targets.
/// * `ctx` - Unit lowering context.
fn resolve_giving_targets(
    targets: &[RoundedTarget],
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(HirPlace, HirRounding)> {
    let mut out = Vec::with_capacity(targets.len());
    for rt in targets {
        if let Some(pl) = resolve_place(&rt.target, ctx) {
            validate_arith_category(
                pl.effective_ty.category(),
                EditedTargetPolicy::AllowNumericEdited,
                rt.target.span,
                ctx.sink,
            );
            out.push((
                pl,
                map_rounding(rt.rounding, ctx.default_rounding, ctx.interner),
            ));
        }
    }
    out
}

/// Lowers `SizeErrorHandlers` into `(on_size_error, not_on_size_error)`.
///
/// # Arguments
///
/// * `se` - AST size error handlers.
/// * `ctx` - Unit lowering context.
fn lower_size_error(
    se: &SizeErrorHandlers,
    ctx: &mut UnitLowerCtx<'_>,
) -> (Vec<HirStmt>, Vec<HirStmt>) {
    let mut a = Vec::new();
    let mut b = Vec::new();
    lower_stmt_slice(&se.on_size_error, &mut a, ctx);
    if let Some(first) = se.on_size_error.first()
        && a.is_empty()
    {
        a.push(HirStmt::Sentence {
            body: Vec::new(),
            span: first.span(),
        });
    }
    lower_stmt_slice(&se.not_on_size_error, &mut b, ctx);
    if let Some(first) = se.not_on_size_error.first()
        && b.is_empty()
    {
        b.push(HirStmt::Sentence {
            body: Vec::new(),
            span: first.span(),
        });
    }
    (a, b)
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

/// Maps AST [`RoundingSpec`] to [`HirRounding`] across all eight ISO/IEC 1989:2023 modes.
///
/// # Arguments
///
/// * `r` - AST rounding spec.
/// * `default_rounding` - Unit default `ROUNDED` mode (`OPTIONS. DEFAULT ROUNDED`).
/// * `interner` - Symbol interner for resolving explicit `MODE IS ...` keywords.
#[must_use]
fn map_rounding(
    r: RoundingSpec,
    default_rounding: HirRounding,
    interner: &SymbolInterner,
) -> HirRounding {
    match r {
        RoundingSpec::Unrounded => HirRounding::Truncate,
        RoundingSpec::Rounded(None) => default_rounding,
        RoundingSpec::Rounded(Some(sym)) => match interner.resolve_canonical(sym).unwrap_or("") {
            "TRUNCATION" => HirRounding::Truncate,
            "NEAREST-EVEN" => HirRounding::NearestEven,
            "NEAREST-TOWARD-ZERO" => HirRounding::NearestTowardZero,
            "PROHIBITED" => HirRounding::Prohibited,
            "TOWARD-GREATER" => HirRounding::TowardGreater,
            "TOWARD-LESSER" => HirRounding::TowardLesser,
            "AWAY-FROM-ZERO" => HirRounding::AwayFromZero,
            _ => HirRounding::NearestAwayFromZero,
        },
    }
}

/// Maps AST [`RelOp`] to [`HirRelOp`].
///
/// # Arguments
///
/// * `op` - AST relational operator.
#[must_use]
const fn map_rel_op(op: RelOp) -> HirRelOp {
    match op {
        RelOp::Eq => HirRelOp::Eq,
        RelOp::Ne => HirRelOp::Ne,
        RelOp::Lt => HirRelOp::Lt,
        RelOp::Le => HirRelOp::Le,
        RelOp::Gt => HirRelOp::Gt,
        RelOp::Ge => HirRelOp::Ge,
    }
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
