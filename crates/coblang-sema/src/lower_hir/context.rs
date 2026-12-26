//! Cohesive `context` submodule for `lower_hir`.

use super::corresponding_and_init::{
    collect_multi_record_lock_files, extract_picture_context, register_special_names,
    run_unit_lowering_pipeline,
};
use super::table_sort_and_misc::map_rounding;
use super::{
    ActiveUnitRole, BUILTIN_SYMBOL_NAMES, BuiltinSymbols, GroupLowerEnv, LoweredUnitBodyArtifacts,
    ProgramTreeFrame, SolvedUnitDataAndFiles, StmtExceptionCheckPolicy, UnitAstSlice, UnitLowerCtx,
    is_arithmetic_osvs, lower_unit_parts,
};
use crate::layout::{DataLayoutEnv, SolvedDataLayout, solve_data_division_with_preload};
use crate::picture::PictureContext;
use crate::symbols::{ResolvedSymbol, SymbolTable};
use coblang_common::{
    CoblangError, DataItemId, ProcedureId, ProgramUnitId, Result, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, OdoSlidePolicy, SymbolInterner,
    WarningGroup,
};
use coblang_hir::{
    HirDataItem, HirFileConnector, HirFunction, HirModule, HirProgram, HirRounding,
    ResolvedHirModule,
};
use coblang_syntax::ast::{
    CommonVisibility, CompilationGroup, CompilationUnit, DataDivision, EnvironmentDivision,
    InitialState, ProcedureDivision, ProgramAttributes, ProgramUnit, Recursivity, RoundingSpec,
    Stmt,
};
use std::collections::{BTreeMap, BTreeSet};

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
    pub(super) fn new(interner: &mut SymbolInterner) -> Result<Self> {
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
    pub(super) fn get(&self, name: &'static str) -> SymbolId {
        self.by_name.get(name).copied().unwrap_or(self.zero)
    }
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
pub(super) fn collect_program_tree_strong_sigs(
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
pub(super) fn validate_group_prototypes(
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
pub(super) fn resolve_unit_ext_key(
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
pub(super) fn build_unit_proto_sig_fingerprint(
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
pub(super) fn first_proc_stmt_span(proc_div: &ProcedureDivision) -> Option<SourceSpan> {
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
pub(super) fn lower_top_unit(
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
pub(super) fn lower_program_tree_into(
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
pub(super) fn create_unit_scope_and_preload(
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
pub(super) fn solve_unit_data_and_files(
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
pub(super) fn build_odoslide_override_dialect(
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
pub(super) fn apply_post_layout_unit_hooks(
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
pub(super) fn push_unit_marker_item(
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

/// Builds the unit [`crate::intrinsics::UnitRepositoryScope`] for `parts`.
///
/// # Arguments
///
/// * `parts` - Unit AST divisions.
/// * `env` - Group lowering environment.
pub(super) fn build_unit_repo_scope_for_parts(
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
pub(super) fn count_normal_procedures(proc_div: &ProcedureDivision) -> u32 {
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
pub(super) fn lower_unit_body_with_ctx(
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
