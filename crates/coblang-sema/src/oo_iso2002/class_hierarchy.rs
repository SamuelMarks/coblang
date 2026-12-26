//! Cohesive `class_hierarchy` submodule for `oo_iso2002`.

use super::GenericExpansionTables;
use super::invoke_and_interfaces::{
    inject_concrete_arg_defs_into_class, inject_concrete_arg_defs_into_interface,
    substitute_in_cond, sym_canon, sym_orig, synthesize_class_property_methods,
};
use coblang_common::{LevelNumber, Result, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, SymbolInterner};
use coblang_syntax::ast::{
    CallArg, ClassCompartment, ClassUnit, CompilationGroup, CompilationUnit, DataDivision,
    DataEntry, DataEntryName, EnvironmentDivision, Expr, InterfaceUnit, MethodUnit,
    RepositoryParagraph, SetAction, Stmt, SubscriptItem, TypeRole, UsageKind,
};
use std::collections::{BTreeMap, BTreeSet};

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
pub(super) fn build_generic_expansion_tables(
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
pub(super) fn collect_typedef_slices(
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
pub(super) fn expand_unit_repositories(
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
pub(super) fn expand_prog_repositories(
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
pub(super) fn expand_repository_paragraph(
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
pub(super) fn instantiate_generic_class(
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
pub(super) fn instantiate_generic_interface(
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
pub(super) fn build_param_subst(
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
pub(super) fn map_sym(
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
pub(super) fn substitute_in_class(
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
pub(super) fn substitute_in_interface(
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
pub(super) fn substitute_in_compartment(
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
pub(super) fn substitute_in_method(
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
pub(super) fn substitute_in_env(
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
pub(super) fn substitute_in_data(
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
pub(super) fn substitute_in_stmt(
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
pub(super) fn substitute_in_expr(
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
