//! Cohesive `oo_classes` submodule for `m20_xml_json_oo`.

use super::oo_lowering_ext::{sym_canon, sym_orig};
use super::xml_sema::{infer_linkage_item_type, raw_repo_ext_map};
use super::{
    OoGroupCatalog, OoMethodSig, OoMethodSigMaps, OoRepoBindings, OoRepoTarget, OoTypeInfo,
};
use coblang_common::{Dialect, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, FeatureDisposition, SymbolInterner,
    WarningGroup,
};
use coblang_hir::{DataCategory, HirOoCompartment, HirType, JustifiedSpec};
use coblang_syntax::ast::{
    ClassIdClause, ClassModifierKind, ClassUnit, CompilationGroup, CompilationUnit, DataEntry,
    DataEntryName, EnvironmentDivision, InterfaceUnit, MethodPropertyRole, MethodUnit,
    ParamOptionality,
};
use std::collections::{BTreeMap, BTreeSet};

/// Returns `true` if Object-Oriented COBOL is supported under `dialect`.
///
/// # Arguments
/// * `dialect` - Active [`DialectConfig`].
#[must_use]
pub fn oo_supported_in_dialect(dialect: &DialectConfig) -> bool {
    if let Some(&disp) = dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::OoCobol)
    {
        return disp != FeatureDisposition::Unconformable;
    }
    !matches!(dialect.base_dialect, Dialect::Gnu | Dialect::Cobol85)
}

impl OoGroupCatalog {
    /// Builds the group-wide OO catalog and emits class-header / duplicate-ID diagnostics.
    ///
    /// # Arguments
    /// * `group` - Parsed [`CompilationGroup`].
    /// * `dialect` - Active [`DialectConfig`].
    /// * `interner` - Symbol interner.
    /// * `sink` - Compiler diagnostic sink.
    #[must_use]
    pub fn build(
        group: &CompilationGroup,
        dialect: &DialectConfig,
        interner: &SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> Self {
        let is_pre_2014_std = crate::cobol2014::is_pre_cobol2014_standard(dialect);
        let mut cat = Self::default();
        let mut seen_class_ids = BTreeSet::new();
        let mut seen_iface_ids = BTreeSet::new();

        for unit in &group.units {
            match unit {
                CompilationUnit::Function(f) => {
                    let orig = sym_orig(f.function_id.name, interner);
                    let ext_sym = f.function_id.external_alias.unwrap_or(f.function_id.name);
                    let ext_key = sym_canon(ext_sym, interner);
                    cat.functions_by_ext.insert(ext_key, orig);
                }
                CompilationUnit::Class(cls) => {
                    validate_class_modifiers(&cls.class_id, sink);
                    let id_canon = sym_canon(cls.class_id.name, interner);
                    let orig = sym_orig(cls.class_id.name, interner);
                    if !seen_class_ids.insert(id_canon) {
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0007InvalidLayout,
                            Some(cls.class_id.name_span),
                            format!("redefinition of class ID '{orig}'"),
                        ));
                    }
                    let info = extract_class_type_info(cls, is_pre_2014_std, interner, sink);
                    cat.classes_by_ext
                        .insert(info.external_name.to_ascii_uppercase(), info);
                }
                CompilationUnit::Interface(iface) => {
                    let id_canon = sym_canon(iface.interface_id.name, interner);
                    let orig = sym_orig(iface.interface_id.name, interner);
                    if !seen_iface_ids.insert(id_canon) {
                        sink.emit(Diagnostic::error(
                            DiagnosticCode::E0007InvalidLayout,
                            Some(iface.interface_id.name_span),
                            format!("redefinition of interface ID '{orig}'"),
                        ));
                    }
                    let info = extract_interface_type_info(iface, is_pre_2014_std, interner, sink);
                    cat.interfaces_by_ext
                        .insert(info.external_name.to_ascii_uppercase(), info);
                }
                CompilationUnit::Program(_) => {}
            }
        }
        cat
    }

    /// Looks up a method signature on `ext_class` (walking `INHERITS` ancestors).
    ///
    /// # Arguments
    /// * `ext_class` - External class or interface name.
    /// * `method_canon` - Uppercase method name.
    /// * `pref_comp` - Preferred compartment (`None` checks both `Object` and `Factory`).
    #[must_use]
    pub fn lookup_method(
        &self,
        ext_class: &str,
        method_canon: &str,
        pref_comp: Option<HirOoCompartment>,
    ) -> Option<&OoMethodSig> {
        let mut visited = BTreeSet::new();
        self.lookup_method_rec(ext_class, method_canon, pref_comp, &mut visited)
    }

    /// Looks up a data-item `PROPERTY` access mode on `ext_class` (walking `INHERITS` ancestors).
    ///
    /// # Arguments
    ///
    /// * `ext_class` - External class name.
    /// * `prop_canon` - Uppercase canonical property name.
    /// * `pref_comp` - Preferred compartment (`None` checks `Object` then `Factory`).
    #[must_use]
    pub fn lookup_property_access(
        &self,
        ext_class: &str,
        prop_canon: &str,
        pref_comp: Option<HirOoCompartment>,
    ) -> Option<coblang_syntax::ast::DataPropertyAccess> {
        let mut visited = BTreeSet::new();
        self.lookup_property_rec(ext_class, prop_canon, pref_comp, &mut visited)
    }

    /// Recursive helper for [`Self::lookup_property_access`].
    ///
    /// # Arguments
    ///
    /// * `ext_class` - External class name.
    /// * `prop_canon` - Uppercase canonical property name.
    /// * `pref_comp` - Preferred compartment.
    /// * `visited` - Cycle-guard set.
    pub(super) fn lookup_property_rec(
        &self,
        ext_class: &str,
        prop_canon: &str,
        pref_comp: Option<HirOoCompartment>,
        visited: &mut BTreeSet<String>,
    ) -> Option<coblang_syntax::ast::DataPropertyAccess> {
        let key = ext_class.to_ascii_uppercase();
        if !visited.insert(key.clone()) {
            return None;
        }
        let info = self.classes_by_ext.get(&key)?;
        let comps: &[HirOoCompartment] = match pref_comp {
            Some(HirOoCompartment::Factory) => &[HirOoCompartment::Factory],
            Some(HirOoCompartment::Object) => &[HirOoCompartment::Object],
            None => &[HirOoCompartment::Object, HirOoCompartment::Factory],
        };
        for &c in comps {
            if let Some(&acc) = info.properties.get(&(c, prop_canon.to_owned())) {
                return Some(acc);
            }
        }
        for parent in &info.parent_names {
            if let Some(acc) = self.lookup_property_rec(parent, prop_canon, pref_comp, visited) {
                return Some(acc);
            }
        }
        None
    }

    /// Recursive helper for [`Self::lookup_method`].
    ///
    /// # Arguments
    ///
    /// * `ext_class` - External class or interface name.
    /// * `method_canon` - Uppercase canonical method name.
    /// * `pref_comp` - Preferred compartment (`None` checks `Object` then `Factory`).
    /// * `visited` - Cycle-guard set of visited class names.
    pub(super) fn lookup_method_rec<'a>(
        &'a self,
        ext_class: &str,
        method_canon: &str,
        pref_comp: Option<HirOoCompartment>,
        visited: &mut BTreeSet<String>,
    ) -> Option<&'a OoMethodSig> {
        let key = ext_class.to_ascii_uppercase();
        if !visited.insert(key.clone()) {
            return None;
        }
        let info = self
            .classes_by_ext
            .get(&key)
            .or_else(|| self.interfaces_by_ext.get(&key))?;
        let comps: &[HirOoCompartment] = match pref_comp {
            Some(HirOoCompartment::Factory) => &[HirOoCompartment::Factory],
            Some(HirOoCompartment::Object) => &[HirOoCompartment::Object],
            None => &[HirOoCompartment::Object, HirOoCompartment::Factory],
        };
        for &c in comps {
            if let Some(sig) = info.methods.get(&(c, method_canon.to_owned())) {
                return Some(sig);
            }
        }
        for parent in &info.parent_names {
            if let Some(sig) = self.lookup_method_rec(parent, method_canon, pref_comp, visited) {
                return Some(sig);
            }
        }
        None
    }

    /// Collects inherited + own `OBJECT` `WORKING-STORAGE` entries in base-to-derived order.
    ///
    /// # Arguments
    /// * `ext_class` - External class name.
    #[must_use]
    pub fn collect_object_ws_hierarchy(&self, ext_class: &str) -> Vec<DataEntry> {
        let mut out = Vec::new();
        let mut visited = BTreeSet::new();
        self.collect_ws_rec(ext_class, &mut visited, &mut out);
        out
    }

    /// Recursive helper for [`Self::collect_object_ws_hierarchy`].
    ///
    /// # Arguments
    ///
    /// * `ext_class` - External class name.
    /// * `visited` - Cycle-guard set of visited class names.
    /// * `out` - Output `WORKING-STORAGE` entries accumulator.
    pub(super) fn collect_ws_rec(
        &self,
        ext_class: &str,
        visited: &mut BTreeSet<String>,
        out: &mut Vec<DataEntry>,
    ) {
        let key = ext_class.to_ascii_uppercase();
        if !visited.insert(key.clone()) {
            return;
        }
        if let Some(info) = self.classes_by_ext.get(&key) {
            for p in &info.parent_names {
                self.collect_ws_rec(p, visited, out);
            }
            out.extend(info.object_ws_entries.iter().cloned());
        }
    }
}

/// Validates a unit's `REPOSITORY` `CLASS` / `INTERFACE` entries and returns resolved bindings.
///
/// # Arguments
/// * `env_div` - Unit [`EnvironmentDivision`].
/// * `catalog` - Group-wide [`OoGroupCatalog`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
#[must_use]
pub fn validate_and_bind_repository(
    env_div: &EnvironmentDivision,
    catalog: &OoGroupCatalog,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> OoRepoBindings {
    let repo = &env_div.configuration.repository;
    let mut bindings = OoRepoBindings::default();

    for (idx, &(internal_sym, alias_opt)) in repo.classes.iter().enumerate() {
        let sp = repo.class_spans.get(idx).copied();
        let internal_canon = sym_canon(internal_sym, interner);
        let ext_sym = alias_opt.unwrap_or(internal_sym);
        let ext_orig = sym_orig(ext_sym, interner);
        let ext_canon = ext_orig.to_ascii_uppercase();

        if let Some(fn_orig) = catalog.functions_by_ext.get(&ext_canon) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                sp,
                format!("CLASS REPOSITORY entry for '{ext_orig}' does not match its definition"),
            ));
            bindings
                .by_internal
                .insert(internal_canon, OoRepoTarget::WrongFunction(fn_orig.clone()));
        } else {
            if !catalog.classes_by_ext.contains_key(&ext_canon) {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    sp,
                    format!("no definition/prototype seen for CLASS '{ext_orig}'"),
                ));
            }
            bindings
                .by_internal
                .insert(internal_canon, OoRepoTarget::Class(ext_orig));
        }
    }

    for (idx, &(internal_sym, alias_opt)) in repo.interfaces.iter().enumerate() {
        let sp = repo.interface_spans.get(idx).copied();
        let internal_canon = sym_canon(internal_sym, interner);
        let ext_sym = alias_opt.unwrap_or(internal_sym);
        let ext_orig = sym_orig(ext_sym, interner);
        let ext_canon = ext_orig.to_ascii_uppercase();

        if let Some(fn_orig) = catalog.functions_by_ext.get(&ext_canon) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                sp,
                format!(
                    "INTERFACE REPOSITORY entry for '{ext_orig}' does not match its definition"
                ),
            ));
            bindings
                .by_internal
                .insert(internal_canon, OoRepoTarget::WrongFunction(fn_orig.clone()));
        } else {
            if !catalog.interfaces_by_ext.contains_key(&ext_canon) {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    sp,
                    format!("no definition/prototype seen for INTERFACE '{ext_orig}'"),
                ));
            }
            bindings
                .by_internal
                .insert(internal_canon, OoRepoTarget::Interface(ext_orig));
        }
    }

    bindings
}

/// Validates duplicate / conflicting `CLASS-ID` modifiers (`FINAL`, `ABSTRACT`, `PUBLIC`, `INTERNAL`, `PARTIAL`).
///
/// # Arguments
///
/// * `class_id` - Parsed [`ClassIdClause`].
/// * `sink` - Diagnostic sink.
pub(super) fn validate_class_modifiers(class_id: &ClassIdClause, sink: &mut DiagnosticSink) {
    let mut seen_final = false;
    let mut seen_abstract = false;
    let mut seen_public = false;
    let mut seen_internal = false;
    let mut seen_partial = false;

    for &(kind, sp) in &class_id.modifiers {
        match kind {
            ClassModifierKind::Final => {
                if seen_final {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(sp),
                        String::from("duplicate FINAL clause"),
                    ));
                } else if seen_abstract {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(sp),
                        String::from("cannot specify both FINAL and ABSTRACT"),
                    ));
                }
                seen_final = true;
            }
            ClassModifierKind::Abstract => {
                if seen_abstract {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(sp),
                        String::from("duplicate ABSTRACT clause"),
                    ));
                } else if seen_final {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(sp),
                        String::from("cannot specify both FINAL and ABSTRACT"),
                    ));
                }
                seen_abstract = true;
            }
            ClassModifierKind::Public => {
                if seen_public {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(sp),
                        String::from("duplicate PUBLIC clause"),
                    ));
                } else if seen_internal {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(sp),
                        String::from("cannot specify both INTERNAL and PUBLIC"),
                    ));
                }
                seen_public = true;
            }
            ClassModifierKind::Internal => {
                if seen_internal {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(sp),
                        String::from("duplicate INTERNAL clause"),
                    ));
                } else if seen_public {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(sp),
                        String::from("cannot specify both INTERNAL and PUBLIC"),
                    ));
                }
                seen_internal = true;
            }
            ClassModifierKind::Partial => {
                if seen_partial {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0003Syntax,
                        Some(sp),
                        String::from("duplicate PARTIAL clause"),
                    ));
                }
                seen_partial = true;
            }
        }
    }
}

/// Extracts [`OoTypeInfo`] for a [`ClassUnit`].
///
/// # Arguments
///
/// * `cls` - Parsed [`ClassUnit`].
/// * `is_pre_2014_std` - Whether active dialect forbids ISO-2014 method overloading.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn extract_class_type_info(
    cls: &ClassUnit,
    is_pre_2014_std: bool,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> OoTypeInfo {
    let source_name = sym_orig(cls.class_id.name, interner);
    let ext_sym = cls.class_id.external_alias.unwrap_or(cls.class_id.name);
    let external_name = sym_orig(ext_sym, interner);
    let repo_map = raw_repo_ext_map(&cls.environment, interner);
    let parent_names = cls
        .class_id
        .inherits
        .iter()
        .map(|&p| {
            let pc = sym_canon(p, interner);
            repo_map
                .get(&pc)
                .cloned()
                .unwrap_or_else(|| sym_orig(p, interner))
        })
        .collect();

    let mut methods = BTreeMap::new();
    let mut method_overloads = BTreeMap::new();
    let mut properties = BTreeMap::new();
    let mut cls_strong = BTreeSet::new();
    insert_builtin_factory_methods(cls.class_id.name, &mut methods);
    let resolve_impls = |list: &[(SymbolId, SourceSpan)]| -> Vec<String> {
        list.iter()
            .map(|&(s, _)| {
                let c = sym_canon(s, interner);
                let orig = sym_orig(s, interner);
                repo_map.get(&c).cloned().unwrap_or(orig)
            })
            .collect()
    };
    let mut factory_implements = Vec::new();
    if let Some(fac) = &cls.factory {
        factory_implements = resolve_impls(&fac.implements);
        cls_strong = crate::typecheck::collect_data_division_strong_typedefs(
            &fac.data,
            &cls_strong,
            interner,
        );
        record_compartment_properties(
            &fac.data.working_storage,
            HirOoCompartment::Factory,
            &mut properties,
            interner,
        );
        record_compartment_method_sigs(
            &fac.methods,
            HirOoCompartment::Factory,
            &cls_strong,
            (is_pre_2014_std, interner, sink),
            (&mut methods, &mut method_overloads),
        );
    }
    let mut object_implements = Vec::new();
    let mut object_ws_entries = Vec::new();
    if let Some(obj) = &cls.object {
        object_implements = resolve_impls(&obj.implements);
        cls_strong = crate::typecheck::collect_data_division_strong_typedefs(
            &obj.data,
            &cls_strong,
            interner,
        );
        record_compartment_properties(
            &obj.data.working_storage,
            HirOoCompartment::Object,
            &mut properties,
            interner,
        );
        object_ws_entries.clone_from(&obj.data.working_storage);
        record_compartment_method_sigs(
            &obj.methods,
            HirOoCompartment::Object,
            &cls_strong,
            (is_pre_2014_std, interner, sink),
            (&mut methods, &mut method_overloads),
        );
    }
    let is_final = cls
        .class_id
        .modifiers
        .iter()
        .any(|&(k, _)| k == ClassModifierKind::Final);
    let is_abstract = cls
        .class_id
        .modifiers
        .iter()
        .any(|&(k, _)| k == ClassModifierKind::Abstract);
    OoTypeInfo {
        source_name,
        external_name,
        parent_names,
        factory_implements,
        object_implements,
        properties,
        is_final,
        is_abstract,
        methods,
        method_overloads,
        object_ws_entries,
    }
}

/// Registers ISO-2002 built-in `"NEW"` and `"FACTORY-OBJECT"` factory methods on `methods`.
///
/// # Arguments
///
/// * `class_sym` - Class identifier [`SymbolId`].
/// * `methods` - Mutable class method table.
pub(super) fn insert_builtin_factory_methods(
    class_sym: SymbolId,
    methods: &mut BTreeMap<(HirOoCompartment, String), OoMethodSig>,
) {
    let mk_builtin = |comp_target: coblang_syntax::ast::ObjectRefTargetCompartment| OoMethodSig {
        compartment: HirOoCompartment::Factory,
        param_optional: Vec::new(),
        param_types: Vec::new(),
        param_strong_types: Vec::new(),
        param_oo_refs: Vec::new(),
        has_returning: true,
        return_cat: DataCategory::ObjectReference,
        return_ty: HirType::ObjectRef {
            class_sym: Some(class_sym),
        },
        return_strong_type: None,
        return_oo_modifiers: coblang_syntax::ast::ObjectRefModifiers {
            compartment: comp_target,
            polymorphism: coblang_syntax::ast::ObjectRefPolymorphism::ExactOnly,
            explicit_only_span: None,
        },
    };
    methods.insert(
        (HirOoCompartment::Factory, String::from("NEW")),
        mk_builtin(coblang_syntax::ast::ObjectRefTargetCompartment::Object),
    );
    methods.insert(
        (HirOoCompartment::Factory, String::from("FACTORY-OBJECT")),
        mk_builtin(coblang_syntax::ast::ObjectRefTargetCompartment::FactoryOf),
    );
}

/// Records declared `PROPERTY` access modes from `ws` into `out`.
///
/// # Arguments
///
/// * `ws` - Compartment `WORKING-STORAGE` entries.
/// * `comp` - `Factory` vs `Object` compartment.
/// * `out` - Output property table.
/// * `interner` - Symbol interner.
pub(super) fn record_compartment_properties(
    ws: &[DataEntry],
    comp: HirOoCompartment,
    out: &mut BTreeMap<(HirOoCompartment, String), coblang_syntax::ast::DataPropertyAccess>,
    interner: &SymbolInterner,
) {
    for entry in ws {
        if let (Some(acc), DataEntryName::Named(sym)) = (entry.flags.property, entry.name) {
            let _ignored = out.insert((comp, sym_canon(sym, interner)), acc);
        }
    }
}

/// Extracts and validates all [`MethodUnit`] signatures and ISO-2014 overloads in one compartment.
///
/// # Arguments
///
/// * `method_units` - Compartment [`MethodUnit`] slice.
/// * `comp` - `Factory` vs `Object` compartment.
/// * `cls_strong` - Enclosing `STRONG` `TYPEDEF` canonical names.
/// * `env_triple` - `(is_pre_2014_std, interner, sink)` tuple.
/// * `out_maps` - Mutable `(methods, method_overloads)` pair.
pub(super) fn record_compartment_method_sigs(
    method_units: &[MethodUnit],
    comp: HirOoCompartment,
    cls_strong: &BTreeSet<String>,
    env_triple: (bool, &SymbolInterner, &mut DiagnosticSink),
    out_maps: OoMethodSigMaps<'_>,
) {
    let (is_pre_2014_std, interner, sink) = env_triple;
    let (methods, method_overloads) = out_maps;
    for m in method_units {
        let (mname, sig) = extract_method_sig(m, comp, cls_strong, interner);
        let sig_tag = crate::cobol2014::encode_oo_param_sig_tag(&sig, interner);
        let list = method_overloads.entry((comp, mname.clone())).or_default();
        crate::cobol2014::validate_and_record_oo_overload(
            list,
            &mname,
            &sig_tag,
            sig.clone(),
            m.method_id.span,
            (is_pre_2014_std, sink),
        );
        methods.entry((comp, mname)).or_insert(sig);
    }
}

/// Extracts [`OoTypeInfo`] for an [`InterfaceUnit`].
///
/// # Arguments
///
/// * `iface` - Parsed [`InterfaceUnit`].
/// * `is_pre_2014_std` - Whether active dialect forbids ISO-2014 method overloading.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn extract_interface_type_info(
    iface: &InterfaceUnit,
    is_pre_2014_std: bool,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> OoTypeInfo {
    let source_name = sym_orig(iface.interface_id.name, interner);
    let ext_sym = iface
        .interface_id
        .external_alias
        .unwrap_or(iface.interface_id.name);
    let external_name = sym_orig(ext_sym, interner);
    let repo_map = raw_repo_ext_map(&iface.environment, interner);
    let parent_names = iface
        .interface_id
        .inherits
        .iter()
        .map(|&p| {
            let pc = sym_canon(p, interner);
            repo_map
                .get(&pc)
                .cloned()
                .unwrap_or_else(|| sym_orig(p, interner))
        })
        .collect();
    let empty_strong = BTreeSet::new();
    let mut methods = BTreeMap::new();
    let mut method_overloads = BTreeMap::new();
    for m in &iface.methods {
        let (mname, sig) = extract_method_sig(m, HirOoCompartment::Object, &empty_strong, interner);
        let sig_tag = crate::cobol2014::encode_oo_param_sig_tag(&sig, interner);
        let list = method_overloads
            .entry((HirOoCompartment::Object, mname.clone()))
            .or_default();
        crate::cobol2014::validate_and_record_oo_overload(
            list,
            &mname,
            &sig_tag,
            sig.clone(),
            m.method_id.span,
            (is_pre_2014_std, sink),
        );
        methods
            .entry((HirOoCompartment::Object, mname))
            .or_insert(sig);
    }
    OoTypeInfo {
        source_name,
        external_name,
        parent_names,
        factory_implements: Vec::new(),
        object_implements: Vec::new(),
        properties: BTreeMap::new(),
        is_final: false,
        is_abstract: false,
        methods,
        method_overloads,
        object_ws_entries: Vec::new(),
    }
}

/// Extracts `(UPPERCASE_METHOD_NAME, OoMethodSig)` from an AST [`MethodUnit`].
///
/// # Arguments
///
/// * `m` - Parsed [`MethodUnit`].
/// * `compartment` - Owning `Factory` or `Object` compartment.
/// * `inherited_strong` - Enclosing compartment `STRONG` `TYPEDEF` canonical names.
/// * `interner` - Symbol interner.
pub(super) fn extract_method_sig(
    m: &MethodUnit,
    compartment: HirOoCompartment,
    inherited_strong: &BTreeSet<String>,
    interner: &SymbolInterner,
) -> (String, OoMethodSig) {
    let ext_sym = m.method_id.external_alias.unwrap_or(m.method_id.name);
    let mname = match m.method_id.property_role {
        MethodPropertyRole::StandardMethod => sym_canon(ext_sym, interner),
        MethodPropertyRole::GetProperty => format!("__GET_{}", sym_canon(ext_sym, interner)),
        MethodPropertyRole::SetProperty => format!("__SET_{}", sym_canon(ext_sym, interner)),
    };
    let param_optional = m
        .procedure
        .header
        .using_params
        .iter()
        .map(|p| p.optionality == ParamOptionality::Optional)
        .collect();
    let (param_strong_types, return_strong_type) = crate::typecheck::collect_unit_formal_strong_sig(
        &m.data,
        &m.procedure.header,
        inherited_strong,
        interner,
    );
    let lookup_oo = |sym: SymbolId| {
        m.data
            .linkage
            .iter()
            .find(|e| e.name == DataEntryName::Named(sym))
            .and_then(|e| match e.usage {
                Some(coblang_syntax::ast::UsageKind::ObjectReference(cls)) => {
                    Some((cls, e.flags.obj_ref_modifiers))
                }
                _ => None,
            })
    };
    let param_oo_refs = m
        .procedure
        .header
        .using_params
        .iter()
        .map(|p| lookup_oo(p.name))
        .collect();
    let return_oo_modifiers = m
        .procedure
        .header
        .returning
        .and_then(lookup_oo)
        .map_or_else(Default::default, |(_, mods)| mods);
    let param_types = m
        .procedure
        .header
        .using_params
        .iter()
        .map(|p| infer_linkage_item_type(&m.data, p.name, interner).1)
        .collect();
    let (has_returning, return_cat, return_ty) = m.procedure.header.returning.map_or(
        (
            false,
            DataCategory::Alphanumeric,
            HirType::Alphanumeric {
                byte_len: 32,
                justified: JustifiedSpec::Left,
            },
        ),
        |rsym| {
            let (cat, ty) = infer_linkage_item_type(&m.data, rsym, interner);
            (true, cat, ty)
        },
    );
    (
        mname,
        OoMethodSig {
            compartment,
            param_optional,
            param_types,
            param_strong_types,
            param_oo_refs,
            has_returning,
            return_cat,
            return_ty,
            return_strong_type,
            return_oo_modifiers,
        },
    )
}
