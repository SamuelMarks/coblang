//! ISO/IEC 1989:2002 Object-Oriented COBOL generics, properties, interface conformance, and subtyping.

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{DataItemId, LevelNumber, Result, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, SymbolInterner};
use coblang_hir::{HirConstValue, HirExpr, HirFigurative, HirM20Expr, HirOoCompartment, HirType};
use coblang_syntax::ast::{
    CallArg, ClassCompartment, ClassModifierKind, ClassUnit, CompilationGroup, CompilationUnit,
    Condition, CorrespondingMode, DataDivision, DataEntry, DataEntryName, DataPropertyAccess,
    DataRef, DataRefModifier, EnvironmentDivision, Expr, ExternalLinkage, InterfaceUnit,
    MethodIdClause, MethodPropertyRole, MethodUnit, ObjectRefModifiers, ObjectRefPolymorphism,
    ObjectRefTargetCompartment, ParamOptionality, PassingMode, ProcedureDivision, ProcedureHeader,
    QualifiedName, RepositoryParagraph, Sentence, SetAction, Stmt, SubscriptItem, TypeRole,
    UsageKind, UsingParam,
};

use crate::lower_hir::UnitLowerCtx;
use crate::m20_xml_json_oo::{OoGroupCatalog, OoMethodSig, OoRepoBindings, OoRepoTarget};

/// Static compile-time type summary of an `OBJECT REFERENCE` expression or formal parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OoRefStaticType {
    /// Resolved uppercase external class or interface name (`None` for universal `OBJECT REFERENCE`).
    pub class_ext: Option<String>,
    /// Compartment (`Object` vs `FactoryOf`) and polymorphism (`Polymorphic` vs `ExactOnly`) modifiers.
    pub modifiers: ObjectRefModifiers,
    /// `true` when the expression is the figurative constant `NULL` / `NULLS`.
    pub is_null: bool,
}

/// Collected templates and type definitions used during generic OO monomorphization.
struct GenericExpansionTables {
    /// Generic `CLASS-ID ... USING` templates keyed by canonical uppercase name.
    generic_classes: BTreeMap<String, ClassUnit>,
    /// Generic `INTERFACE-ID ... USING` templates keyed by canonical uppercase name.
    generic_interfaces: BTreeMap<String, InterfaceUnit>,
    /// Global `01`/`77` `IS TYPEDEF` entry slices keyed by canonical uppercase name.
    typedefs: BTreeMap<String, Vec<DataEntry>>,
    /// Known concrete class canonical names (`internal -> external_sym`).
    known_classes: BTreeMap<String, SymbolId>,
    /// Known concrete interface canonical names (`internal -> external_sym`).
    known_interfaces: BTreeMap<String, SymbolId>,
    /// Monomorphized unit keys already emitted.
    instantiated: BTreeSet<String>,
}

/// Monomorphizes `CLASS-ID ... USING` / `INTERFACE-ID ... USING` templates expanded via `REPOSITORY ... EXPANDS`
/// and synthesizes getter/setter `MethodUnit`s for data-item `PROPERTY` clauses.
///
/// # Arguments
///
/// * `group` - Input [`CompilationGroup`] AST.
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] only if symbol interning fails.
pub fn preprocess_oo_compilation_group(
    group: &CompilationGroup,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<CompilationGroup> {
    let mut tables = build_generic_expansion_tables(group, interner);
    let mut units: Vec<CompilationUnit> = group
        .units
        .iter()
        .filter(|u| match u {
            CompilationUnit::Class(c) => c.class_id.using_params.is_empty(),
            CompilationUnit::Interface(i) => i.interface_id.using_params.is_empty(),
            CompilationUnit::Program(_) | CompilationUnit::Function(_) => true,
        })
        .cloned()
        .collect();

    let mut cursor = 0_usize;
    while let Some(unit) = units.get_mut(cursor) {
        let mut newly_spawned = Vec::new();
        expand_unit_repositories(unit, &mut tables, &mut newly_spawned, interner, sink)?;
        units.extend(newly_spawned);
        cursor += 1;
    }

    for unit in &mut units {
        if let CompilationUnit::Class(cls) = unit {
            synthesize_class_property_methods(cls, interner)?;
        }
    }

    Ok(CompilationGroup {
        units,
        turn_directives: group.turn_directives.clone(),
        dpc_in_data_directives: group.dpc_in_data_directives.clone(),
        span: group.span,
    })
}

/// Scans `group` to populate [`GenericExpansionTables`] with generic templates, `TYPEDEF` slices, and concrete OO names.
///
/// # Arguments
///
/// * `group` - Input [`CompilationGroup`].
/// * `interner` - Shared [`SymbolInterner`].
fn build_generic_expansion_tables(
    group: &CompilationGroup,
    interner: &SymbolInterner,
) -> GenericExpansionTables {
    let mut tables = GenericExpansionTables {
        generic_classes: BTreeMap::new(),
        generic_interfaces: BTreeMap::new(),
        typedefs: BTreeMap::new(),
        known_classes: BTreeMap::new(),
        known_interfaces: BTreeMap::new(),
        instantiated: BTreeSet::new(),
    };
    for unit in &group.units {
        match unit {
            CompilationUnit::Program(pr) => {
                collect_typedef_slices(&pr.data.working_storage, &mut tables.typedefs, interner);
            }
            CompilationUnit::Function(fu) => {
                collect_typedef_slices(&fu.data.working_storage, &mut tables.typedefs, interner);
            }
            CompilationUnit::Class(cls) => {
                if let Some(fac) = &cls.factory {
                    collect_typedef_slices(
                        &fac.data.working_storage,
                        &mut tables.typedefs,
                        interner,
                    );
                }
                if let Some(obj) = &cls.object {
                    collect_typedef_slices(
                        &obj.data.working_storage,
                        &mut tables.typedefs,
                        interner,
                    );
                }
                let key = sym_canon(cls.class_id.name, interner);
                if cls.class_id.using_params.is_empty() {
                    let ext = cls.class_id.external_alias.unwrap_or(cls.class_id.name);
                    let _ignored = tables.known_classes.insert(key, ext);
                } else {
                    let _ignored = tables.generic_classes.insert(key, cls.clone());
                }
            }
            CompilationUnit::Interface(iface) => {
                let key = sym_canon(iface.interface_id.name, interner);
                if iface.interface_id.using_params.is_empty() {
                    let ext = iface
                        .interface_id
                        .external_alias
                        .unwrap_or(iface.interface_id.name);
                    let _ignored = tables.known_interfaces.insert(key, ext);
                } else {
                    let _ignored = tables.generic_interfaces.insert(key, iface.clone());
                }
            }
        }
    }
    tables
}

/// Extracts `01`/`77` `IS TYPEDEF` entry slices from `entries` into `out`.
///
/// # Arguments
///
/// * `entries` - Section [`DataEntry`] slice.
/// * `out` - Output map from canonical uppercase `TYPEDEF` name to its contiguous entry slice.
/// * `interner` - Symbol interner.
fn collect_typedef_slices(
    entries: &[DataEntry],
    out: &mut BTreeMap<String, Vec<DataEntry>>,
    interner: &SymbolInterner,
) {
    let mut idx = 0_usize;
    while let Some(root) = entries.get(idx) {
        if matches!(root.flags.type_role, TypeRole::Typedef { .. }) {
            let root_lvl = root.level.as_u8();
            let mut end = idx + 1;
            while let Some(next) = entries.get(end) {
                match next.level {
                    LevelNumber::Condition88 | LevelNumber::Constant78 => end += 1,
                    LevelNumber::Hierarchy(l) if root_lvl == 1 && l > root_lvl => end += 1,
                    _ => break,
                }
            }
            if let DataEntryName::Named(sym) = root.name {
                let slice: Vec<DataEntry> =
                    entries.iter().skip(idx).take(end - idx).cloned().collect();
                let _ignored = out.insert(sym_canon(sym, interner), slice);
            }
            idx = end;
        } else {
            idx += 1;
        }
    }
}

/// Expands all `REPOSITORY ... EXPANDS ... USING` clauses inside `unit` and any nested programs/methods.
///
/// # Arguments
///
/// * `unit` - Mutable [`CompilationUnit`] being scanned.
/// * `tables` - Mutable [`GenericExpansionTables`].
/// * `spawned` - Newly monomorphized [`CompilationUnit`] accumulator.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn expand_unit_repositories(
    unit: &mut CompilationUnit,
    tables: &mut GenericExpansionTables,
    spawned: &mut Vec<CompilationUnit>,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<()> {
    match unit {
        CompilationUnit::Program(pr) => {
            expand_prog_repositories(pr, tables, spawned, interner, sink)?;
        }
        CompilationUnit::Function(fu) => {
            expand_repository_paragraph(
                &mut fu.environment.configuration.repository,
                tables,
                spawned,
                interner,
                sink,
            )?;
        }
        CompilationUnit::Class(cls) => {
            expand_repository_paragraph(
                &mut cls.environment.configuration.repository,
                tables,
                spawned,
                interner,
                sink,
            )?;
            if let Some(fac) = &mut cls.factory {
                for m in &mut fac.methods {
                    expand_repository_paragraph(
                        &mut m.environment.configuration.repository,
                        tables,
                        spawned,
                        interner,
                        sink,
                    )?;
                }
            }
            if let Some(obj) = &mut cls.object {
                for m in &mut obj.methods {
                    expand_repository_paragraph(
                        &mut m.environment.configuration.repository,
                        tables,
                        spawned,
                        interner,
                        sink,
                    )?;
                }
            }
        }
        CompilationUnit::Interface(iface) => {
            expand_repository_paragraph(
                &mut iface.environment.configuration.repository,
                tables,
                spawned,
                interner,
                sink,
            )?;
        }
    }
    Ok(())
}

/// Recursively expands `REPOSITORY` paragraphs across a [`coblang_syntax::ast::ProgramUnit`] and its nested programs.
///
/// # Arguments
///
/// * `pr` - Mutable [`coblang_syntax::ast::ProgramUnit`].
/// * `tables` - Mutable [`GenericExpansionTables`].
/// * `spawned` - Newly monomorphized [`CompilationUnit`] accumulator.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn expand_prog_repositories(
    pr: &mut coblang_syntax::ast::ProgramUnit,
    tables: &mut GenericExpansionTables,
    spawned: &mut Vec<CompilationUnit>,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<()> {
    expand_repository_paragraph(
        &mut pr.environment.configuration.repository,
        tables,
        spawned,
        interner,
        sink,
    )?;
    for nested in &mut pr.nested_programs {
        expand_prog_repositories(nested, tables, spawned, interner, sink)?;
    }
    Ok(())
}

/// Monomorphizes `class_expands` and `interface_expands` inside a single [`RepositoryParagraph`].
///
/// # Arguments
///
/// * `repo` - Mutable [`RepositoryParagraph`].
/// * `tables` - Mutable [`GenericExpansionTables`].
/// * `spawned` - Newly monomorphized [`CompilationUnit`] accumulator.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn expand_repository_paragraph(
    repo: &mut RepositoryParagraph,
    tables: &mut GenericExpansionTables,
    spawned: &mut Vec<CompilationUnit>,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<()> {
    let cls_expands = core::mem::take(&mut repo.class_expands);
    for (idx, exp_opt) in cls_expands.into_iter().enumerate() {
        let Some(exp) = exp_opt else {
            continue;
        };
        if let Some(mono_sym) =
            instantiate_generic_class(&exp, repo, tables, spawned, interner, sink)?
        {
            for slot in repo.classes.iter_mut().skip(idx).take(1) {
                slot.1 = Some(mono_sym);
            }
        }
    }

    let iface_expands = core::mem::take(&mut repo.interface_expands);
    for (idx, exp_opt) in iface_expands.into_iter().enumerate() {
        let Some(exp) = exp_opt else {
            continue;
        };
        if let Some(mono_sym) =
            instantiate_generic_interface(&exp, repo, tables, spawned, interner, sink)?
        {
            for slot in repo.interfaces.iter_mut().skip(idx).take(1) {
                slot.1 = Some(mono_sym);
            }
        }
    }
    repo.classes.retain(|&(sym, ext)| {
        ext.is_some()
            || !tables
                .generic_classes
                .contains_key(&sym_canon(sym, interner))
    });
    repo.interfaces.retain(|&(sym, ext)| {
        ext.is_some()
            || !tables
                .generic_interfaces
                .contains_key(&sym_canon(sym, interner))
    });
    Ok(())
}

/// Validates and monomorphizes one `CLASS ... EXPANDS template USING ...` specification.
///
/// # Arguments
///
/// * `exp` - Parsed [`coblang_syntax::ast::RepositoryExpandsSpec`].
/// * `caller_repo` - Caller's [`RepositoryParagraph`] providing external aliases for OO arguments.
/// * `tables` - Mutable [`GenericExpansionTables`].
/// * `spawned` - Newly monomorphized [`CompilationUnit`] accumulator.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn instantiate_generic_class(
    exp: &coblang_syntax::ast::RepositoryExpandsSpec,
    caller_repo: &RepositoryParagraph,
    tables: &mut GenericExpansionTables,
    spawned: &mut Vec<CompilationUnit>,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<Option<SymbolId>> {
    let tpl_canon = sym_canon(exp.template_name, interner);
    let tpl_orig = sym_orig(exp.template_name, interner);
    let Some(tpl_cls) = tables.generic_classes.get(&tpl_canon).cloned() else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(exp.span),
            format!("generic CLASS template '{tpl_orig}' not found"),
        ));
        return Ok(None);
    };
    let expected = tpl_cls.class_id.using_params.len();
    let found = exp.using_args.len();
    if found != expected {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(exp.span),
            format!(
                "generic CLASS '{tpl_orig}' expects {expected} USING parameters, found {found}"
            ),
        ));
        return Ok(None);
    }

    let arg_canons: Vec<String> = exp
        .using_args
        .iter()
        .map(|&s| sym_canon(s, interner))
        .collect();
    let mono_key = format!("{tpl_canon}${}", arg_canons.join("$"));
    let mono_sym = interner.intern(&mono_key)?;
    if tables.instantiated.insert(mono_key.clone()) {
        let subst = build_param_subst(&tpl_cls.class_id.using_params, &exp.using_args, interner);
        let mut mono_cls = tpl_cls;
        mono_cls.class_id.name = mono_sym;
        mono_cls.class_id.external_alias = Some(mono_sym);
        mono_cls.class_id.using_params.clear();
        substitute_in_class(&mut mono_cls, &subst, interner);
        inject_concrete_arg_defs_into_class(
            &mut mono_cls,
            &exp.using_args,
            caller_repo,
            tables,
            interner,
        );
        let _ignored = tables.known_classes.insert(mono_key, mono_sym);
        spawned.push(CompilationUnit::Class(mono_cls));
    }
    Ok(Some(mono_sym))
}

/// Validates and monomorphizes one `INTERFACE ... EXPANDS template USING ...` specification.
///
/// # Arguments
///
/// * `exp` - Parsed [`coblang_syntax::ast::RepositoryExpandsSpec`].
/// * `caller_repo` - Caller's [`RepositoryParagraph`] providing external aliases for OO arguments.
/// * `tables` - Mutable [`GenericExpansionTables`].
/// * `spawned` - Newly monomorphized [`CompilationUnit`] accumulator.
/// * `interner` - Mutable [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn instantiate_generic_interface(
    exp: &coblang_syntax::ast::RepositoryExpandsSpec,
    caller_repo: &RepositoryParagraph,
    tables: &mut GenericExpansionTables,
    spawned: &mut Vec<CompilationUnit>,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<Option<SymbolId>> {
    let tpl_canon = sym_canon(exp.template_name, interner);
    let tpl_orig = sym_orig(exp.template_name, interner);
    let Some(tpl_iface) = tables.generic_interfaces.get(&tpl_canon).cloned() else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(exp.span),
            format!("generic INTERFACE template '{tpl_orig}' not found"),
        ));
        return Ok(None);
    };
    let expected = tpl_iface.interface_id.using_params.len();
    let found = exp.using_args.len();
    if found != expected {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(exp.span),
            format!(
                "generic INTERFACE '{tpl_orig}' expects {expected} USING parameters, found {found}"
            ),
        ));
        return Ok(None);
    }

    let arg_canons: Vec<String> = exp
        .using_args
        .iter()
        .map(|&s| sym_canon(s, interner))
        .collect();
    let mono_key = format!("{tpl_canon}${}", arg_canons.join("$"));
    let mono_sym = interner.intern(&mono_key)?;
    if tables.instantiated.insert(mono_key.clone()) {
        let subst = build_param_subst(
            &tpl_iface.interface_id.using_params,
            &exp.using_args,
            interner,
        );
        let mut mono_iface = tpl_iface;
        mono_iface.interface_id.name = mono_sym;
        mono_iface.interface_id.external_alias = Some(mono_sym);
        mono_iface.interface_id.using_params.clear();
        substitute_in_interface(&mut mono_iface, &subst, interner);
        inject_concrete_arg_defs_into_interface(
            &mut mono_iface,
            &exp.using_args,
            caller_repo,
            tables,
            interner,
        );
        let _ignored = tables.known_interfaces.insert(mono_key, mono_sym);
        spawned.push(CompilationUnit::Interface(mono_iface));
    }
    Ok(Some(mono_sym))
}

/// Builds a map from formal generic parameter canonical uppercase names to concrete argument [`SymbolId`]s.
///
/// # Arguments
///
/// * `params` - Formal generic parameter symbols.
/// * `args` - Concrete `USING` argument symbols.
/// * `interner` - Symbol interner.
fn build_param_subst(
    params: &[SymbolId],
    args: &[SymbolId],
    interner: &SymbolInterner,
) -> BTreeMap<String, SymbolId> {
    params
        .iter()
        .zip(args)
        .map(|(&p, &a)| (sym_canon(p, interner), a))
        .collect()
}

/// Maps `sym` through `subst` when its canonical name matches a generic formal parameter.
///
/// # Arguments
///
/// * `sym` - Candidate [`SymbolId`].
/// * `subst` - Active generic parameter substitution map.
/// * `interner` - Symbol interner.
fn map_sym(
    sym: SymbolId,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) -> SymbolId {
    let key = sym_canon(sym, interner);
    subst.get(&key).copied().unwrap_or(sym)
}

/// Substitutes generic formal parameters throughout a cloned [`ClassUnit`].
///
/// # Arguments
///
/// * `cls` - Mutable cloned [`ClassUnit`].
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
fn substitute_in_class(
    cls: &mut ClassUnit,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) {
    for p in &mut cls.class_id.inherits {
        *p = map_sym(*p, subst, interner);
    }
    substitute_in_env(&mut cls.environment, subst, interner);
    if let Some(fac) = &mut cls.factory {
        substitute_in_compartment(fac, subst, interner);
    }
    if let Some(obj) = &mut cls.object {
        substitute_in_compartment(obj, subst, interner);
    }
}

/// Substitutes generic formal parameters throughout a cloned [`InterfaceUnit`].
///
/// # Arguments
///
/// * `iface` - Mutable cloned [`InterfaceUnit`].
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
fn substitute_in_interface(
    iface: &mut InterfaceUnit,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) {
    for p in &mut iface.interface_id.inherits {
        *p = map_sym(*p, subst, interner);
    }
    substitute_in_env(&mut iface.environment, subst, interner);
    for m in &mut iface.methods {
        substitute_in_method(m, subst, interner);
    }
}

/// Substitutes generic formal parameters inside a [`ClassCompartment`].
///
/// # Arguments
///
/// * `comp` - Mutable [`ClassCompartment`].
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
fn substitute_in_compartment(
    comp: &mut ClassCompartment,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) {
    for (imp_sym, _) in &mut comp.implements {
        *imp_sym = map_sym(*imp_sym, subst, interner);
    }
    substitute_in_data(&mut comp.data, subst, interner);
    for m in &mut comp.methods {
        substitute_in_method(m, subst, interner);
    }
}

/// Substitutes generic formal parameters inside a [`MethodUnit`].
///
/// # Arguments
///
/// * `m` - Mutable [`MethodUnit`].
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
fn substitute_in_method(
    m: &mut MethodUnit,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) {
    substitute_in_env(&mut m.environment, subst, interner);
    substitute_in_data(&mut m.data, subst, interner);
    for sent in &mut m.procedure.initial_sentences {
        for st in &mut sent.statements {
            substitute_in_stmt(st, subst, interner);
        }
    }
    for para in &mut m.procedure.paragraphs {
        for sent in &mut para.sentences {
            for st in &mut sent.statements {
                substitute_in_stmt(st, subst, interner);
            }
        }
    }
    for sec in &mut m.procedure.sections {
        for sent in &mut sec.initial_sentences {
            for st in &mut sent.statements {
                substitute_in_stmt(st, subst, interner);
            }
        }
        for para in &mut sec.paragraphs {
            for sent in &mut para.sentences {
                for st in &mut sent.statements {
                    substitute_in_stmt(st, subst, interner);
                }
            }
        }
    }
}

/// Substitutes generic formal parameters inside an [`EnvironmentDivision`]'s `REPOSITORY`.
///
/// # Arguments
///
/// * `env` - Mutable [`EnvironmentDivision`].
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
fn substitute_in_env(
    env: &mut EnvironmentDivision,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) {
    let repo = &mut env.configuration.repository;
    for (int_sym, alias_opt) in &mut repo.classes {
        *int_sym = map_sym(*int_sym, subst, interner);
        if let Some(al) = alias_opt {
            *al = map_sym(*al, subst, interner);
        }
    }
    for (int_sym, alias_opt) in &mut repo.interfaces {
        *int_sym = map_sym(*int_sym, subst, interner);
        if let Some(al) = alias_opt {
            *al = map_sym(*al, subst, interner);
        }
    }
    for exp in repo.class_expands.iter_mut().flatten() {
        exp.template_name = map_sym(exp.template_name, subst, interner);
        for a in &mut exp.using_args {
            *a = map_sym(*a, subst, interner);
        }
    }
    for exp in repo.interface_expands.iter_mut().flatten() {
        exp.template_name = map_sym(exp.template_name, subst, interner);
        for a in &mut exp.using_args {
            *a = map_sym(*a, subst, interner);
        }
    }
}

/// Substitutes generic formal parameters across all `DataEntry` declarations in `data`.
///
/// # Arguments
///
/// * `data` - Mutable [`DataDivision`].
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
fn substitute_in_data(
    data: &mut DataDivision,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) {
    for entries in [
        &mut data.working_storage,
        &mut data.local_storage,
        &mut data.linkage,
    ] {
        for entry in entries {
            if let Some(UsageKind::ObjectReference(Some(ref mut cls_sym))) = entry.usage {
                *cls_sym = map_sym(*cls_sym, subst, interner);
            }
            match &mut entry.flags.type_role {
                TypeRole::TypeInstance { type_sym, .. } => {
                    *type_sym = map_sym(*type_sym, subst, interner);
                }
                TypeRole::Typedef {
                    base: Some((base_sym, _)),
                    ..
                } => {
                    *base_sym = map_sym(*base_sym, subst, interner);
                }
                _ => {}
            }
        }
    }
}

/// Substitutes generic parameter class/type symbols inside common OO statements (`INVOKE`, `MOVE`, `SET`, `IF`).
///
/// # Arguments
///
/// * `stmt` - Mutable [`Stmt`] AST node.
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
fn substitute_in_stmt(
    stmt: &mut Stmt,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) {
    match stmt {
        Stmt::Invoke { receiver, args, .. } => {
            substitute_in_expr(receiver, subst, interner);
            for a in args {
                if let CallArg::Value { expr, .. } = a {
                    substitute_in_expr(expr, subst, interner);
                }
            }
        }
        Stmt::Move { source, .. } => substitute_in_expr(source, subst, interner),
        Stmt::Set { actions, .. } => {
            for act in actions {
                if let SetAction::ToValue { value, .. } = act {
                    substitute_in_expr(value, subst, interner);
                }
            }
        }
        Stmt::If {
            condition,
            then_body,
            else_body,
            ..
        } => {
            substitute_in_cond(condition, subst, interner);
            for s in then_body {
                substitute_in_stmt(s, subst, interner);
            }
            for s in else_body {
                substitute_in_stmt(s, subst, interner);
            }
        }
        _ => {}
    }
}

/// Substitutes generic formal parameter symbols inside an [`Expr`] (such as `INVOKE T "NEW"` or `T::"NEW"()`).
///
/// # Arguments
///
/// * `expr` - Mutable [`Expr`] AST node.
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
fn substitute_in_expr(
    expr: &mut Expr,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) {
    match expr {
        Expr::Data(dref) => {
            if dref.name.qualifiers.is_empty() && dref.subscripts.is_empty() {
                dref.name.base = map_sym(dref.name.base, subst, interner);
            }
        }
        Expr::InlineInvoke { receiver, args, .. } => {
            substitute_in_expr(receiver, subst, interner);
            for a in args {
                if let CallArg::Value { expr: ae, .. } = a {
                    substitute_in_expr(ae, subst, interner);
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            substitute_in_expr(lhs, subst, interner);
            substitute_in_expr(rhs, subst, interner);
        }
        Expr::Unary { operand, .. } => substitute_in_expr(operand, subst, interner),
        Expr::FunctionCall { args, .. } => {
            for item in args {
                if let SubscriptItem::Expr(ae) = item {
                    substitute_in_expr(ae, subst, interner);
                }
            }
        }
        Expr::Literal { .. } => {}
    }
}

/// Substitutes generic formal parameter symbols inside a [`Condition`].
///
/// # Arguments
///
/// * `cond` - Mutable [`Condition`] AST node.
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
fn substitute_in_cond(
    cond: &mut Condition,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) {
    match cond {
        Condition::Relation { subject, rhs, .. } => {
            substitute_in_expr(subject, subst, interner);
            substitute_in_abbrev_rhs(rhs, subst, interner);
        }
        Condition::Not { inner, .. } => substitute_in_cond(inner, subst, interner),
        Condition::And { lhs, rhs, .. }
        | Condition::Xor { lhs, rhs, .. }
        | Condition::Or { lhs, rhs, .. } => {
            substitute_in_cond(lhs, subst, interner);
            substitute_in_cond(rhs, subst, interner);
        }
        _ => {}
    }
}

/// Substitutes generic formal parameter symbols inside an [`coblang_syntax::ast::AbbrevRhs`].
///
/// # Arguments
///
/// * `rhs` - Mutable [`coblang_syntax::ast::AbbrevRhs`] AST node.
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
fn substitute_in_abbrev_rhs(
    rhs: &mut coblang_syntax::ast::AbbrevRhs,
    subst: &BTreeMap<String, SymbolId>,
    interner: &SymbolInterner,
) {
    match rhs {
        coblang_syntax::ast::AbbrevRhs::Leaf { object, .. } => {
            substitute_in_expr(object, subst, interner);
        }
        coblang_syntax::ast::AbbrevRhs::Binary { lhs, rhs, .. } => {
            substitute_in_abbrev_rhs(lhs, subst, interner);
            substitute_in_abbrev_rhs(rhs, subst, interner);
        }
    }
}

/// Injects concrete `TYPEDEF` templates and `REPOSITORY` `CLASS`/`INTERFACE` imports for `using_args` into `cls`.
///
/// # Arguments
///
/// * `cls` - Monomorphized [`ClassUnit`].
/// * `using_args` - Concrete `USING` argument symbols.
/// * `caller_repo` - Caller's [`RepositoryParagraph`].
/// * `tables` - [`GenericExpansionTables`] containing global `TYPEDEF`s and OO declarations.
/// * `interner` - Symbol interner.
fn inject_concrete_arg_defs_into_class(
    cls: &mut ClassUnit,
    using_args: &[SymbolId],
    caller_repo: &RepositoryParagraph,
    tables: &GenericExpansionTables,
    interner: &SymbolInterner,
) {
    let mut td_prefix = Vec::new();
    for &arg_sym in using_args {
        let canon = sym_canon(arg_sym, interner);
        if let Some(td_slice) = tables.typedefs.get(&canon) {
            td_prefix.extend_from_slice(td_slice);
        }
        inject_arg_into_repo(
            &mut cls.environment.configuration.repository,
            arg_sym,
            &canon,
            caller_repo,
            tables,
            interner,
        );
    }
    if !td_prefix.is_empty() {
        if let Some(fac) = &mut cls.factory {
            prepend_missing_typedefs(&mut fac.data.working_storage, &td_prefix);
            for m in &mut fac.methods {
                prepend_missing_typedefs(&mut m.data.working_storage, &td_prefix);
            }
        }
        if let Some(obj) = &mut cls.object {
            prepend_missing_typedefs(&mut obj.data.working_storage, &td_prefix);
            for m in &mut obj.methods {
                prepend_missing_typedefs(&mut m.data.working_storage, &td_prefix);
            }
        }
    }
}

/// Injects concrete `TYPEDEF` templates and `REPOSITORY` imports for `using_args` into `iface`.
///
/// # Arguments
///
/// * `iface` - Monomorphized [`InterfaceUnit`].
/// * `using_args` - Concrete `USING` argument symbols.
/// * `caller_repo` - Caller's [`RepositoryParagraph`].
/// * `tables` - [`GenericExpansionTables`].
/// * `interner` - Symbol interner.
fn inject_concrete_arg_defs_into_interface(
    iface: &mut InterfaceUnit,
    using_args: &[SymbolId],
    caller_repo: &RepositoryParagraph,
    tables: &GenericExpansionTables,
    interner: &SymbolInterner,
) {
    let mut td_prefix = Vec::new();
    for &arg_sym in using_args {
        let canon = sym_canon(arg_sym, interner);
        if let Some(td_slice) = tables.typedefs.get(&canon) {
            td_prefix.extend_from_slice(td_slice);
        }
        inject_arg_into_repo(
            &mut iface.environment.configuration.repository,
            arg_sym,
            &canon,
            caller_repo,
            tables,
            interner,
        );
    }
    if !td_prefix.is_empty() {
        for m in &mut iface.methods {
            prepend_missing_typedefs(&mut m.data.working_storage, &td_prefix);
        }
    }
}

/// Registers `arg_sym` in `dst_repo` if `arg_sym` names a known `CLASS` or `INTERFACE`.
///
/// # Arguments
///
/// * `dst_repo` - Destination [`RepositoryParagraph`] on the monomorphized unit.
/// * `arg_sym` - Concrete `USING` argument [`SymbolId`].
/// * `canon` - Uppercase canonical name of `arg_sym`.
/// * `caller_repo` - Caller's [`RepositoryParagraph`].
/// * `tables` - [`GenericExpansionTables`].
/// * `interner` - Symbol interner.
fn inject_arg_into_repo(
    dst_repo: &mut RepositoryParagraph,
    arg_sym: SymbolId,
    canon: &str,
    caller_repo: &RepositoryParagraph,
    tables: &GenericExpansionTables,
    interner: &SymbolInterner,
) {
    let caller_cls_alias = caller_repo
        .classes
        .iter()
        .find(|&&(s, _)| sym_canon(s, interner) == canon)
        .map(|&(_, al)| al);
    if let Some(alias_opt) =
        caller_cls_alias.or_else(|| tables.known_classes.get(canon).copied().map(Some))
    {
        dst_repo
            .classes
            .retain(|&(s, _)| sym_canon(s, interner) != canon);
        dst_repo.classes.push((arg_sym, alias_opt));
        return;
    }
    let caller_if_alias = caller_repo
        .interfaces
        .iter()
        .find(|&&(s, _)| sym_canon(s, interner) == canon)
        .map(|&(_, al)| al);
    if let Some(alias_opt) =
        caller_if_alias.or_else(|| tables.known_interfaces.get(canon).copied().map(Some))
    {
        dst_repo
            .interfaces
            .retain(|&(s, _)| sym_canon(s, interner) != canon);
        dst_repo.interfaces.push((arg_sym, alias_opt));
    }
}

/// Prepends `td_prefix` entries onto `ws` if not already declared.
///
/// # Arguments
///
/// * `ws` - Target `WORKING-STORAGE` entry vector.
/// * `td_prefix` - `TYPEDEF` entries to prepend.
fn prepend_missing_typedefs(ws: &mut Vec<DataEntry>, td_prefix: &[DataEntry]) {
    let mut combined = td_prefix.to_vec();
    combined.append(ws);
    *ws = combined;
}

/// Synthesizes `GET PROPERTY` and `SET PROPERTY` methods on `cls.factory` and `cls.object`.
///
/// # Arguments
///
/// * `cls` - Mutable [`ClassUnit`].
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn synthesize_class_property_methods(
    cls: &mut ClassUnit,
    interner: &mut SymbolInterner,
) -> Result<()> {
    if let Some(fac) = &mut cls.factory {
        synthesize_compartment_properties(fac, interner)?;
    }
    if let Some(obj) = &mut cls.object {
        synthesize_compartment_properties(obj, interner)?;
    }
    Ok(())
}

/// Synthesizes missing getter/setter `MethodUnit`s for `PROPERTY` items in `comp.data.working_storage`.
///
/// # Arguments
///
/// * `comp` - Mutable [`ClassCompartment`].
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn synthesize_compartment_properties(
    comp: &mut ClassCompartment,
    interner: &mut SymbolInterner,
) -> Result<()> {
    let mut local_typedefs = BTreeMap::new();
    collect_typedef_slices(&comp.data.working_storage, &mut local_typedefs, interner);
    let td_entries: Vec<DataEntry> = local_typedefs.into_values().flatten().collect();

    let ws = &comp.data.working_storage;
    let mut idx = 0_usize;
    let mut new_methods = Vec::new();
    while let Some(root) = ws.get(idx) {
        let root_lvl = root.level.as_u8();
        let mut end = idx + 1;
        if root_lvl == 1 {
            while let Some(next) = ws.get(end) {
                match next.level {
                    LevelNumber::Condition88 | LevelNumber::Constant78 => end += 1,
                    LevelNumber::Hierarchy(l) if l > 1 => end += 1,
                    _ => break,
                }
            }
        }
        if let (Some(access), DataEntryName::Named(prop_sym)) = (root.flags.property, root.name) {
            let entry_slice: Vec<DataEntry> =
                ws.iter().skip(idx).take(end - idx).cloned().collect();
            let prop_canon = sym_canon(prop_sym, interner);
            let has_get = comp.methods.iter().any(|m| {
                m.method_id.property_role == MethodPropertyRole::GetProperty
                    && sym_canon(m.method_id.name, interner) == prop_canon
            });
            let has_set = comp.methods.iter().any(|m| {
                m.method_id.property_role == MethodPropertyRole::SetProperty
                    && sym_canon(m.method_id.name, interner) == prop_canon
            });
            if matches!(
                access,
                DataPropertyAccess::GetAndSet | DataPropertyAccess::GetOnly
            ) && !has_get
            {
                new_methods.push(build_synthesized_property_method(
                    prop_sym,
                    root.span,
                    &entry_slice,
                    &td_entries,
                    MethodPropertyRole::GetProperty,
                    interner,
                )?);
            }
            if matches!(
                access,
                DataPropertyAccess::GetAndSet | DataPropertyAccess::SetOnly
            ) && !has_set
            {
                new_methods.push(build_synthesized_property_method(
                    prop_sym,
                    root.span,
                    &entry_slice,
                    &td_entries,
                    MethodPropertyRole::SetProperty,
                    interner,
                )?);
            }
        }
        idx = end;
    }
    comp.methods.extend(new_methods);
    Ok(())
}

/// Builds a synthesized `GET PROPERTY` or `SET PROPERTY` [`MethodUnit`] for `prop_sym`.
///
/// # Arguments
///
/// * `prop_sym` - Property field [`SymbolId`].
/// * `sp` - Source span of the property declaration.
/// * `entry_slice` - Field root entry + subordinate entries from compartment `WORKING-STORAGE`.
/// * `td_entries` - Compartment-level `TYPEDEF` entries so `TYPE TO` resolves in `LINKAGE`.
/// * `role` - `GetProperty` vs `SetProperty`.
/// * `interner` - Mutable [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
fn build_synthesized_property_method(
    prop_sym: SymbolId,
    sp: SourceSpan,
    entry_slice: &[DataEntry],
    td_entries: &[DataEntry],
    role: MethodPropertyRole,
    interner: &mut SymbolInterner,
) -> Result<MethodUnit> {
    let param_sym = interner.intern("__OO_PROP_LINK_PARAM")?;
    let (linkage, is_ref_usage) = prepare_property_linkage_slice(entry_slice, param_sym);
    let (header, copy_stmt) =
        build_property_proc_header_and_stmt(prop_sym, param_sym, role, is_ref_usage, sp);
    let data = DataDivision {
        working_storage: td_entries.to_vec(),
        linkage,
        ..DataDivision::default()
    };

    Ok(MethodUnit {
        method_id: MethodIdClause {
            name: prop_sym,
            external_alias: None,
            property_role: role,
            span: sp,
        },
        environment: EnvironmentDivision::default(),
        data,
        procedure: ProcedureDivision {
            header,
            declaratives: Vec::new(),
            initial_sentences: vec![Sentence {
                statements: vec![
                    copy_stmt,
                    Stmt::Goback {
                        returning: None,
                        span: sp,
                    },
                ],
                span: sp,
            }],
            paragraphs: Vec::new(),
            sections: Vec::new(),
            span: Some(sp),
        },
        span: sp,
    })
}

/// Clones `entry_slice` into a `LINKAGE SECTION` parameter named `param_sym` and classifies reference usages.
///
/// # Arguments
///
/// * `entry_slice` - Property entry slice from `WORKING-STORAGE`.
/// * `param_sym` - Synthesized linkage parameter [`SymbolId`].
fn prepare_property_linkage_slice(
    entry_slice: &[DataEntry],
    param_sym: SymbolId,
) -> (Vec<DataEntry>, bool) {
    let mut linkage = entry_slice.to_vec();
    let is_ref_usage = linkage.first().is_some_and(|e| {
        matches!(
            e.usage,
            Some(
                UsageKind::ObjectReference(_)
                    | UsageKind::Pointer
                    | UsageKind::ProgramPointer
                    | UsageKind::FunctionPointer
                    | UsageKind::AsyncHandle
                    | UsageKind::Index
            )
        )
    });
    for first in linkage.iter_mut().take(1) {
        if !matches!(
            first.level,
            LevelNumber::Hierarchy(1) | LevelNumber::Independent77
        ) {
            first.level = LevelNumber::Hierarchy(1);
        }
        first.name = DataEntryName::Named(param_sym);
        first.redefines = None;
        first.value = None;
        first.flags.property = None;
        first.flags.external = ExternalLinkage::Internal;
    }
    (linkage, is_ref_usage)
}

/// Builds `(ProcedureHeader, copy_stmt)` for a synthesized `GET PROPERTY` or `SET PROPERTY` method.
///
/// # Arguments
///
/// * `prop_sym` - Property field [`SymbolId`].
/// * `param_sym` - Synthesized linkage parameter [`SymbolId`].
/// * `role` - `GetProperty` vs `SetProperty`.
/// * `is_ref_usage` - `true` when `SET dst TO src` is required instead of `MOVE`.
/// * `sp` - Source span.
fn build_property_proc_header_and_stmt(
    prop_sym: SymbolId,
    param_sym: SymbolId,
    role: MethodPropertyRole,
    is_ref_usage: bool,
    sp: SourceSpan,
) -> (ProcedureHeader, Stmt) {
    let mk_dref = |sym: SymbolId| DataRef {
        modifier: DataRefModifier::Plain,
        name: QualifiedName {
            base: sym,
            qualifiers: Vec::new(),
            span: sp,
        },
        subscripts: Vec::new(),
        refmod: None,
        span: sp,
    };
    let (header, src_sym, dst_sym) = if role == MethodPropertyRole::GetProperty {
        (
            ProcedureHeader {
                returning: Some(param_sym),
                ..ProcedureHeader::default()
            },
            prop_sym,
            param_sym,
        )
    } else {
        (
            ProcedureHeader {
                using_params: vec![UsingParam {
                    mode: PassingMode::ByReference,
                    optionality: ParamOptionality::Required,
                    name: param_sym,
                    span: sp,
                }],
                ..ProcedureHeader::default()
            },
            param_sym,
            prop_sym,
        )
    };
    let copy_stmt = if is_ref_usage {
        Stmt::Set {
            actions: vec![SetAction::ToValue {
                targets: vec![mk_dref(dst_sym)],
                value: Expr::Data(mk_dref(src_sym)),
            }],
            span: sp,
        }
    } else {
        Stmt::Move {
            mode: CorrespondingMode::Standard,
            source: Expr::Data(mk_dref(src_sym)),
            targets: vec![mk_dref(dst_sym)],
            span: sp,
        }
    };
    (header, copy_stmt)
}

/// Validates `FACTORY IMPLEMENTS` and `OBJECT IMPLEMENTS` conformance on `cls`, returning all
/// implemented `OBJECT` interface external names (including transitive super-interfaces).
///
/// # Arguments
///
/// * `cls` - Parsed [`ClassUnit`].
/// * `external_name` - Class external linkage name.
/// * `repo` - Class [`OoRepoBindings`].
/// * `catalog` - Group [`OoGroupCatalog`].
/// * `interner` - Symbol interner.
/// * `sink` - Compiler [`DiagnosticSink`].
pub fn validate_class_implements_conformance(
    cls: &ClassUnit,
    external_name: &str,
    repo: &OoRepoBindings,
    catalog: &OoGroupCatalog,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Vec<String> {
    let is_abstract = cls
        .class_id
        .modifiers
        .iter()
        .any(|&(k, _)| k == ClassModifierKind::Abstract);
    let cls_orig = sym_orig(cls.class_id.name, interner);

    if let Some(fac) = &cls.factory {
        let _ignored = check_compartment_implements(
            (&cls_orig, external_name, is_abstract),
            HirOoCompartment::Factory,
            &fac.implements,
            repo,
            catalog,
            interner,
            sink,
        );
    }
    cls.object.as_ref().map_or_else(Vec::new, |obj| {
        check_compartment_implements(
            (&cls_orig, external_name, is_abstract),
            HirOoCompartment::Object,
            &obj.implements,
            repo,
            catalog,
            interner,
            sink,
        )
    })
}

/// Checks `IMPLEMENTS` interface bindings and method conformance for a single compartment.
///
/// # Arguments
///
/// * `cls_meta` - `(cls_orig, cls_ext, is_abstract)` tuple.
/// * `comp` - `Factory` vs `Object` compartment.
/// * `implements` - Declared `(iface_sym, span)` list.
/// * `repo` - Class [`OoRepoBindings`].
/// * `catalog` - Group [`OoGroupCatalog`].
/// * `interner` - Symbol interner.
/// * `sink` - Compiler [`DiagnosticSink`].
fn check_compartment_implements(
    cls_meta: (&str, &str, bool),
    comp: HirOoCompartment,
    implements: &[(SymbolId, SourceSpan)],
    repo: &OoRepoBindings,
    catalog: &OoGroupCatalog,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Vec<String> {
    let (cls_orig, cls_ext, is_abstract) = cls_meta;
    let comp_label = match comp {
        HirOoCompartment::Factory => "FACTORY",
        HirOoCompartment::Object => "OBJECT",
    };
    let mut all_ifaces = Vec::new();
    for &(if_sym, sp) in implements {
        let if_orig = sym_orig(if_sym, interner);
        let if_canon = if_orig.to_ascii_uppercase();
        let iface_ext = match repo.by_internal.get(&if_canon) {
            Some(OoRepoTarget::Interface(ext)) => ext.clone(),
            Some(OoRepoTarget::Class(_)) => {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(sp),
                    format!("IMPLEMENTS target '{if_orig}' is a CLASS, expected INTERFACE"),
                ));
                continue;
            }
            Some(OoRepoTarget::WrongFunction(_)) | None => {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(sp),
                    format!("implemented INTERFACE '{if_orig}' not found in REPOSITORY paragraph"),
                ));
                continue;
            }
        };

        let mut required_methods = Vec::new();
        let mut visited = BTreeSet::new();
        let mut seen_req = BTreeSet::new();
        collect_interface_methods_rec(
            &iface_ext,
            catalog,
            &mut visited,
            &mut all_ifaces,
            &mut seen_req,
            &mut required_methods,
        );
        if is_abstract {
            continue;
        }
        for (mname, ovl_dispatch, req_sig) in required_methods {
            verify_single_implemented_method(
                (cls_orig, cls_ext, comp_label),
                (&if_orig, sp),
                (&mname, &ovl_dispatch, &req_sig),
                comp,
                catalog,
                sink,
            );
        }
    }
    all_ifaces
}

/// Checks that `cls_ext` (`comp`) implements a single required interface method overload `(mname, ovl_dispatch, req_sig)`.
///
/// # Arguments
///
/// * `cls_labels` - `(cls_orig, cls_ext, comp_label)` triple.
/// * `if_site` - `(if_orig, sp)` pair.
/// * `req` - `(mname, ovl_dispatch, req_sig)` required interface method overload.
/// * `comp` - Target compartment (`Factory` or `Object`).
/// * `catalog` - Group [`OoGroupCatalog`].
/// * `sink` - Compiler [`DiagnosticSink`].
fn verify_single_implemented_method(
    cls_labels: (&str, &str, &str),
    if_site: (&str, SourceSpan),
    req: (&str, &str, &OoMethodSig),
    comp: HirOoCompartment,
    catalog: &OoGroupCatalog,
    sink: &mut DiagnosticSink,
) {
    let (cls_orig, cls_ext, comp_label) = cls_labels;
    let (if_orig, sp) = if_site;
    let (mname, ovl_dispatch, req_sig) = req;
    let candidates = collect_class_comp_overloads(cls_ext, mname, comp, catalog);
    if candidates.is_empty() {
        if let Some(cls_sig) = catalog.lookup_method(cls_ext, mname, Some(comp)) {
            if !method_sig_conforms_to_interface(cls_sig, req_sig) {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(sp),
                    format!(
                        "method '{mname}' in CLASS '{cls_orig}' ({comp_label}) does not match signature in INTERFACE '{if_orig}'"
                    ),
                ));
            }
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(sp),
                format!(
                    "CLASS '{cls_orig}' ({comp_label}) does not implement method '{mname}' required by INTERFACE '{if_orig}'"
                ),
            ));
        }
        return;
    }
    let matched = candidates
        .iter()
        .find(|(d, _)| d == ovl_dispatch)
        .map(|(_, s)| *s)
        .or_else(|| {
            (candidates.len() == 1)
                .then(|| candidates.first().map(|(_, s)| *s))
                .flatten()
        });
    if matched.is_none_or(|cls_sig| !method_sig_conforms_to_interface(cls_sig, req_sig)) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(sp),
            format!(
                "method '{mname}' in CLASS '{cls_orig}' ({comp_label}) does not match signature in INTERFACE '{if_orig}'"
            ),
        ));
    }
}

/// Collects overloaded `(dispatch_name, &OoMethodSig)` implementations for `(comp, mname)` across `cls_ext` and its ancestors.
///
/// # Arguments
///
/// * `cls_ext` - External class name.
/// * `mname` - Uppercase canonical method name.
/// * `comp` - Target compartment (`Factory` or `Object`).
/// * `catalog` - Group [`OoGroupCatalog`].
fn collect_class_comp_overloads<'a>(
    cls_ext: &str,
    mname: &str,
    comp: HirOoCompartment,
    catalog: &'a OoGroupCatalog,
) -> Vec<(String, &'a OoMethodSig)> {
    let mut out = Vec::new();
    let mut visited = BTreeSet::new();
    let mut seen_disp = BTreeSet::new();
    let mut queue = vec![cls_ext.to_ascii_uppercase()];
    while let Some(cur) = queue.pop() {
        if !visited.insert(cur.clone()) {
            continue;
        }
        let Some(info) = catalog.classes_by_ext.get(&cur) else {
            continue;
        };
        if let Some(list) = info.method_overloads.get(&(comp, mname.to_owned())) {
            for (d, s) in list {
                if seen_disp.insert(d.clone()) {
                    out.push((d.clone(), s));
                }
            }
        }
        for p in info.parent_names.iter().rev() {
            queue.push(p.to_ascii_uppercase());
        }
    }
    out
}

/// Recursively collects all interface external names and required method signatures across `iface_ext` and its super-interfaces.
///
/// # Arguments
///
/// * `iface_ext` - External interface name.
/// * `catalog` - Group [`OoGroupCatalog`].
/// * `visited` - Cycle-guard set.
/// * `out_ifaces` - Accumulated interface external names.
/// * `seen_req` - Already-collected `ovl_dispatch` keys.
/// * `out_methods` - Accumulated required `(UPPER_METHOD_NAME, ovl_dispatch, OoMethodSig)` triples.
fn collect_interface_methods_rec(
    iface_ext: &str,
    catalog: &OoGroupCatalog,
    visited: &mut BTreeSet<String>,
    out_ifaces: &mut Vec<String>,
    seen_req: &mut BTreeSet<String>,
    out_methods: &mut Vec<(String, String, OoMethodSig)>,
) {
    let key = iface_ext.to_ascii_uppercase();
    if !visited.insert(key.clone()) {
        return;
    }
    out_ifaces.push(key.clone());
    let Some(info) = catalog.interfaces_by_ext.get(&key) else {
        return;
    };
    for ((_, mname), list) in &info.method_overloads {
        for (d, sig) in list {
            if seen_req.insert(d.clone()) {
                out_methods.push((mname.clone(), d.clone(), sig.clone()));
            }
        }
    }
    for ((_, mname), sig) in &info.methods {
        if !info
            .method_overloads
            .contains_key(&(HirOoCompartment::Object, mname.clone()))
            && seen_req.insert(mname.clone())
        {
            out_methods.push((mname.clone(), mname.clone(), sig.clone()));
        }
    }
    for parent in &info.parent_names {
        collect_interface_methods_rec(parent, catalog, visited, out_ifaces, seen_req, out_methods);
    }
}

/// Returns `true` when class method signature `cls_sig` conforms to interface method signature `req_sig`.
///
/// # Arguments
///
/// * `cls_sig` - Concrete class [`OoMethodSig`].
/// * `req_sig` - Required interface [`OoMethodSig`].
fn method_sig_conforms_to_interface(cls_sig: &OoMethodSig, req_sig: &OoMethodSig) -> bool {
    if cls_sig.param_optional != req_sig.param_optional
        || cls_sig.has_returning != req_sig.has_returning
        || cls_sig.param_strong_types != req_sig.param_strong_types
        || cls_sig.return_strong_type != req_sig.return_strong_type
    {
        return false;
    }
    if req_sig.has_returning && cls_sig.return_cat != req_sig.return_cat {
        return false;
    }
    true
}

/// Returns `true` when `sub_ext` equals `super_ext` or transitively inherits/implements `super_ext`.
///
/// # Arguments
///
/// * `sub_ext` - Candidate derived class or interface external name.
/// * `super_ext` - Candidate base class or interface external name.
/// * `comp` - Compartment (`Object` vs `FactoryOf`) for interface `IMPLEMENTS` edges.
/// * `catalog` - Group [`OoGroupCatalog`].
#[must_use]
pub fn is_oo_subtype(
    sub_ext: &str,
    super_ext: &str,
    comp: ObjectRefTargetCompartment,
    catalog: &OoGroupCatalog,
) -> bool {
    let target = super_ext.to_ascii_uppercase();
    let mut stack = vec![sub_ext.to_ascii_uppercase()];
    let mut visited = BTreeSet::new();
    while let Some(cur) = stack.pop() {
        if cur == target {
            return true;
        }
        if !visited.insert(cur.clone()) {
            continue;
        }
        if let Some(cls) = catalog.classes_by_ext.get(&cur) {
            for p in &cls.parent_names {
                stack.push(p.to_ascii_uppercase());
            }
            let impls = match comp {
                ObjectRefTargetCompartment::Object => &cls.object_implements,
                ObjectRefTargetCompartment::FactoryOf => &cls.factory_implements,
            };
            for imp in impls {
                stack.push(imp.to_ascii_uppercase());
            }
        } else if let Some(iface) = catalog.interfaces_by_ext.get(&cur) {
            for p in &iface.parent_names {
                stack.push(p.to_ascii_uppercase());
            }
        }
    }
    false
}

/// Resolves the [`OoRefStaticType`] of a [`DataItemId`] declared with `USAGE OBJECT REFERENCE`.
///
/// # Arguments
///
/// * `item_id` - Data item identifier.
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn resolve_item_oo_ref_type(
    item_id: DataItemId,
    ctx: &UnitLowerCtx<'_>,
) -> Option<OoRefStaticType> {
    ctx.layout
        .items
        .get(item_id.as_u32() as usize)
        .and_then(|it| {
            let HirType::ObjectRef { class_sym } = it.ty else {
                return None;
            };
            let modifiers = ctx
                .layout
                .obj_ref_modifiers
                .get(&item_id)
                .copied()
                .unwrap_or_default();
            let class_ext = class_sym.and_then(|cs| resolve_class_sym_ext(cs, ctx));
            Some(OoRefStaticType {
                class_ext,
                modifiers,
                is_null: false,
            })
        })
}

/// Resolves an internal `OBJECT REFERENCE` class/interface [`SymbolId`] to its external uppercase name.
///
/// # Arguments
///
/// * `csym` - Class/interface symbol (`ACTIVE-CLASS` or `REPOSITORY` identifier).
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn resolve_class_sym_ext(csym: SymbolId, ctx: &UnitLowerCtx<'_>) -> Option<String> {
    let canon = sym_canon(csym, ctx.interner);
    if canon == "ACTIVE-CLASS" {
        return ctx
            .oo_method
            .map(|m| m.external_class_name.to_ascii_uppercase());
    }
    match ctx.oo_repo.by_internal.get(&canon) {
        Some(OoRepoTarget::Class(ext) | OoRepoTarget::Interface(ext)) => {
            Some(ext.to_ascii_uppercase())
        }
        Some(OoRepoTarget::WrongFunction(_)) => None,
        None => Some(canon),
    }
}

/// Infers the [`OoRefStaticType`] of a lowered source expression (`NULL`, `SELF`, data item, or inline `INVOKE`).
///
/// # Arguments
///
/// * `hir_expr` - Lowered [`HirExpr`].
/// * `ctx` - Unit lowering context.
#[must_use]
pub(crate) fn infer_hir_expr_oo_ref_type(
    hir_expr: &HirExpr,
    ctx: &UnitLowerCtx<'_>,
) -> Option<OoRefStaticType> {
    match hir_expr {
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Null),
            ..
        } => Some(OoRefStaticType {
            class_ext: None,
            modifiers: ObjectRefModifiers::default(),
            is_null: true,
        }),
        HirExpr::Place(pl) => resolve_item_oo_ref_type(pl.item, ctx),
        HirExpr::M20(m20) => match m20.as_ref() {
            HirM20Expr::OoSelf { .. } => {
                let menv = ctx.oo_method?;
                let comp = match menv.compartment {
                    HirOoCompartment::Object => ObjectRefTargetCompartment::Object,
                    HirOoCompartment::Factory => ObjectRefTargetCompartment::FactoryOf,
                };
                let is_final = ctx
                    .oo_catalog
                    .classes_by_ext
                    .get(&menv.external_class_name.to_ascii_uppercase())
                    .is_some_and(|c| c.is_final);
                Some(OoRefStaticType {
                    class_ext: Some(menv.external_class_name.to_ascii_uppercase()),
                    modifiers: ObjectRefModifiers {
                        compartment: comp,
                        polymorphism: if is_final {
                            ObjectRefPolymorphism::ExactOnly
                        } else {
                            ObjectRefPolymorphism::Polymorphic
                        },
                        explicit_only_span: None,
                    },
                    is_null: false,
                })
            }
            HirM20Expr::OoInlineInvoke(inv) => {
                let HirType::ObjectRef { class_sym } = inv.return_ty else {
                    return None;
                };
                let class_ext = class_sym.and_then(|cs| resolve_class_sym_ext(cs, ctx));
                let modifiers = if matches!(
                    &inv.method_name,
                    HirExpr::Const {
                        value: HirConstValue::Bytes(b),
                        ..
                    } if b.eq_ignore_ascii_case(b"NEW")
                ) {
                    ObjectRefModifiers {
                        compartment: ObjectRefTargetCompartment::Object,
                        polymorphism: ObjectRefPolymorphism::ExactOnly,
                        explicit_only_span: None,
                    }
                } else if matches!(
                    &inv.method_name,
                    HirExpr::Const {
                        value: HirConstValue::Bytes(b),
                        ..
                    } if b.eq_ignore_ascii_case(b"FACTORY-OBJECT")
                ) {
                    ObjectRefModifiers {
                        compartment: ObjectRefTargetCompartment::FactoryOf,
                        polymorphism: ObjectRefPolymorphism::ExactOnly,
                        explicit_only_span: None,
                    }
                } else {
                    ObjectRefModifiers::default()
                };
                Some(OoRefStaticType {
                    class_ext,
                    modifiers,
                    is_null: false,
                })
            }
            HirM20Expr::Bit(_) => None,
        },
        _ => None,
    }
}

/// Validates ISO-2002 `OBJECT REFERENCE` assignment compatibility (`FACTORY OF`, `ONLY`, and class/interface subtyping).
///
/// # Arguments
///
/// * `dst` - Destination [`OoRefStaticType`].
/// * `src` - Source [`OoRefStaticType`].
/// * `context_label` - Diagnostic context (`"SET"`, `"INVOKE RETURNING"`, `"INVOKE USING"`).
/// * `span` - Offending statement/argument span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(crate) fn validate_oo_ref_compatibility(
    dst: &OoRefStaticType,
    src: &OoRefStaticType,
    context_label: &str,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if dst.modifiers.polymorphism == ObjectRefPolymorphism::ExactOnly
        && let Some(ref d_cls) = dst.class_ext
        && ctx.oo_catalog.interfaces_by_ext.contains_key(d_cls)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(dst.modifiers.explicit_only_span.unwrap_or(span)),
            format!("OBJECT REFERENCE ONLY cannot specify INTERFACE '{d_cls}'"),
        ));
        return;
    }
    if src.is_null {
        return;
    }
    let dst_is_universal =
        dst.class_ext.is_none() && dst.modifiers.compartment == ObjectRefTargetCompartment::Object;
    if dst_is_universal && src.modifiers.compartment == ObjectRefTargetCompartment::Object {
        return;
    }
    if dst.modifiers.compartment != src.modifiers.compartment {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "incompatible OBJECT REFERENCE compartments in {context_label} (FACTORY OF vs OBJECT)"
            ),
        ));
        return;
    }
    let Some(ref d_cls) = dst.class_ext else {
        return;
    };
    let Some(ref s_cls) = src.class_ext else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "cannot assign untyped universal OBJECT REFERENCE to typed '{d_cls}' in {context_label}"
            ),
        ));
        return;
    };
    if dst.modifiers.polymorphism == ObjectRefPolymorphism::ExactOnly {
        if src.modifiers.polymorphism != ObjectRefPolymorphism::ExactOnly || s_cls != d_cls {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!(
                    "OBJECT REFERENCE ONLY '{d_cls}' requires exact class '{d_cls}' in {context_label} (got '{s_cls}')"
                ),
            ));
        }
        return;
    }
    let known_d = ctx.oo_catalog.classes_by_ext.contains_key(d_cls)
        || ctx.oo_catalog.interfaces_by_ext.contains_key(d_cls);
    let known_s = ctx.oo_catalog.classes_by_ext.contains_key(s_cls)
        || ctx.oo_catalog.interfaces_by_ext.contains_key(s_cls);
    if known_d && known_s && !is_oo_subtype(s_cls, d_cls, dst.modifiers.compartment, ctx.oo_catalog)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "incompatible OBJECT REFERENCE types in {context_label}: '{s_cls}' does not conform to '{d_cls}'"
            ),
        ));
    }
}

/// Resolves original spelling of `sym` in `interner`.
///
/// # Arguments
///
/// * `sym` - Interned [`SymbolId`].
/// * `interner` - Symbol interner.
fn sym_orig(sym: SymbolId, interner: &SymbolInterner) -> String {
    interner.resolve_original(sym).unwrap_or("").to_owned()
}

/// Resolves canonical uppercase spelling of `sym` in `interner`.
///
/// # Arguments
///
/// * `sym` - Interned [`SymbolId`].
/// * `interner` - Symbol interner.
fn sym_canon(sym: SymbolId, interner: &SymbolInterner) -> String {
    interner.resolve_canonical(sym).unwrap_or("").to_owned()
}
