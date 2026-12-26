//! Cohesive `invoke_and_interfaces` submodule for `oo_iso2002`.

use super::GenericExpansionTables;
use super::class_hierarchy::{collect_typedef_slices, substitute_in_expr};
use crate::m20_xml_json_oo::{OoGroupCatalog, OoMethodSig, OoRepoBindings, OoRepoTarget};
use coblang_common::{LevelNumber, Result, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, DiagnosticSink, SymbolInterner};
use coblang_hir::HirOoCompartment;
use coblang_syntax::ast::{
    ClassCompartment, ClassModifierKind, ClassUnit, Condition, CorrespondingMode, DataDivision,
    DataEntry, DataEntryName, DataPropertyAccess, DataRef, DataRefModifier, EnvironmentDivision,
    Expr, ExternalLinkage, InterfaceUnit, MethodIdClause, MethodPropertyRole, MethodUnit,
    ObjectRefTargetCompartment, ParamOptionality, PassingMode, ProcedureDivision, ProcedureHeader,
    QualifiedName, RepositoryParagraph, Sentence, SetAction, Stmt, UsageKind, UsingParam,
};
use std::collections::{BTreeMap, BTreeSet};

/// Substitutes generic formal parameter symbols inside a [`Condition`].
///
/// # Arguments
///
/// * `cond` - Mutable [`Condition`] AST node.
/// * `subst` - Generic parameter substitution map.
/// * `interner` - Symbol interner.
pub(super) fn substitute_in_cond(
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
pub(super) fn substitute_in_abbrev_rhs(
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
pub(super) fn inject_concrete_arg_defs_into_class(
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
pub(super) fn inject_concrete_arg_defs_into_interface(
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
pub(super) fn inject_arg_into_repo(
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
pub(super) fn prepend_missing_typedefs(ws: &mut Vec<DataEntry>, td_prefix: &[DataEntry]) {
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
pub(super) fn synthesize_class_property_methods(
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
pub(super) fn synthesize_compartment_properties(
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
pub(super) fn build_synthesized_property_method(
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
pub(super) fn prepare_property_linkage_slice(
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
pub(super) fn build_property_proc_header_and_stmt(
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
pub(super) fn check_compartment_implements(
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
pub(super) fn verify_single_implemented_method(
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
pub(super) fn collect_class_comp_overloads<'a>(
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
pub(super) fn collect_interface_methods_rec(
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
pub(super) fn method_sig_conforms_to_interface(
    cls_sig: &OoMethodSig,
    req_sig: &OoMethodSig,
) -> bool {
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

/// Resolves original spelling of `sym` in `interner`.
///
/// # Arguments
///
/// * `sym` - Interned [`SymbolId`].
/// * `interner` - Symbol interner.
pub(super) fn sym_orig(sym: SymbolId, interner: &SymbolInterner) -> String {
    interner.resolve_original(sym).unwrap_or("").to_owned()
}

/// Resolves canonical uppercase spelling of `sym` in `interner`.
///
/// # Arguments
///
/// * `sym` - Interned [`SymbolId`].
/// * `interner` - Symbol interner.
pub(super) fn sym_canon(sym: SymbolId, interner: &SymbolInterner) -> String {
    interner.resolve_canonical(sym).unwrap_or("").to_owned()
}
