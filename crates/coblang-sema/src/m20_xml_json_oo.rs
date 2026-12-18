//! Semantic validation and HIR lowering for Milestone M20 (`XML GENERATE`/`PARSE`, `JSON GENERATE`/`PARSE`, and Object-Oriented COBOL `CLASS-ID`/`INTERFACE-ID`/`INVOKE`).

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use coblang_common::{DataItemId, Dialect, LevelNumber, Result, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, DpcInDataMode, FeatureDisposition,
    SymbolInterner, WarningGroup, WarningPolicy, XmlParseMode,
};
use coblang_hir::{
    DataCategory, HirCallArg, HirClass, HirDataItem, HirDecimalCommaMode, HirExpr,
    HirGenericSuppressRule, HirJsonDetailMode, HirJsonGenerateStmt, HirJsonParseStmt, HirM20Expr,
    HirM20Stmt, HirMarkupNameOverride, HirModule, HirOoClassSpec, HirOoCompartment,
    HirOoInlineInvokeExpr, HirOoInvokeStmt, HirOoMethodSpec, HirOoReceiver, HirProgram, HirStmt,
    HirStorageSection, HirType, HirXmlAttrMode, HirXmlDeclMode, HirXmlGenerateStmt, HirXmlNodeType,
    HirXmlParseStmt, HirXmlStreamMode, HirXmlValidationSource, JustifiedSpec,
};
use coblang_syntax::ast::{
    BlankWhenZeroMode, CallArg, ClassIdClause, ClassModifierKind, ClassUnit, CommonVisibility,
    CompilationGroup, CompilationUnit, DataClauseCounts, DataDivision, DataEntry, DataEntryName,
    DataRef, DataRefModifier, DecimalPointKind, EnvironmentDivision, EventHandlers, Expr,
    ExternalLinkage, InitialState, InterfaceUnit, JsonBoolClause, JsonDetailPresence,
    JustificationMode, MarkupNameClause, MarkupNameTarget, MarkupSuppressClause,
    MarkupSuppressCond, MarkupSuppressGenericKind, MarkupSuppressNodeKind, MarkupSuppressSubject,
    MethodPropertyRole, MethodUnit, ParamOptionality, PassingMode, ProcedureDivision,
    ProgramAttributes, PrototypeKind, QualifiedName, Recursivity, ResidencyKind,
    StorageLinkageFlags, SyncAlignment, XmlAttrPresence, XmlDeclPresence, XmlNodeTypeClause,
    XmlTypeClause,
};

use crate::lower_hir::{
    GroupLowerEnv, UnitAstSlice, UnitLowerCtx, lower_event_handlers, lower_expr_with_cat,
    lower_unit_parts, resolve_place,
};
use crate::m8_flow::resolve_perform_proc_bounds;
use crate::picture::PictureContext;
use crate::symbols::ResolvedSymbol;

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

/// Pre-extracted signature of an OO `METHOD-ID` for compile-time `INVOKE` validation.
#[derive(Debug, Clone)]
pub struct OoMethodSig {
    /// `Factory` vs `Object` compartment.
    pub compartment: HirOoCompartment,
    /// `true` per `USING` parameter when marked `OPTIONAL`.
    pub param_optional: Vec<bool>,
    /// Inferred formal `LINKAGE` [`HirType`] for each `USING` parameter.
    pub param_types: Vec<HirType>,
    /// Per-parameter nominal `STRONG` `TYPEDEF` canonical names (`None` for non-strong parameters).
    pub param_strong_types: Vec<Option<String>>,
    /// Per-parameter `OBJECT REFERENCE` `(class_sym, modifiers)` constraints, if any.
    pub param_oo_refs: Vec<Option<(Option<SymbolId>, coblang_syntax::ast::ObjectRefModifiers)>>,
    /// Whether `PROCEDURE DIVISION RETURNING` was declared.
    pub has_returning: bool,
    /// Approximate return [`DataCategory`] (`Alphanumeric` or `Numeric`).
    pub return_cat: DataCategory,
    /// Approximate return [`HirType`].
    pub return_ty: HirType,
    /// Nominal `STRONG` `TYPEDEF` canonical name on `RETURNING`, if any.
    pub return_strong_type: Option<String>,
    /// `OBJECT REFERENCE` modifiers on `RETURNING`, if any.
    pub return_oo_modifiers: coblang_syntax::ast::ObjectRefModifiers,
}

/// Summary of a `CLASS-ID` or `INTERFACE-ID` across the compilation group.
#[derive(Debug, Clone)]
pub struct OoTypeInfo {
    /// Source identifier spelling.
    pub source_name: String,
    /// External linkage name (`AS "ext"` if present, else `source_name`).
    pub external_name: String,
    /// Ordered parent internal/external names from `INHERITS`.
    pub parent_names: Vec<String>,
    /// Interfaces implemented by `FACTORY IMPLEMENTS` (resolved external names).
    pub factory_implements: Vec<String>,
    /// Interfaces implemented by `OBJECT IMPLEMENTS` (resolved external names).
    pub object_implements: Vec<String>,
    /// Data-item `PROPERTY` access modes keyed by `(compartment, UPPER_PROP_NAME)`.
    pub properties: BTreeMap<(HirOoCompartment, String), coblang_syntax::ast::DataPropertyAccess>,
    /// Whether `CLASS-ID ... IS FINAL` was specified.
    pub is_final: bool,
    /// Whether `CLASS-ID ... IS ABSTRACT` was specified.
    pub is_abstract: bool,
    /// Per-compartment method table keyed by canonical uppercase method name.
    pub methods: BTreeMap<(HirOoCompartment, String), OoMethodSig>,
    /// Per-compartment overloaded `(dispatch_name, OoMethodSig)` candidates keyed by `(compartment, UPPER_METHOD_NAME)`.
    pub method_overloads: BTreeMap<(HirOoCompartment, String), Vec<(String, OoMethodSig)>>,
    /// Cloned `OBJECT. WORKING-STORAGE` AST entries for subclass field inheritance.
    pub object_ws_entries: Vec<DataEntry>,
}

/// Compilation-group-wide catalog of OO classes, interfaces, and functions.
#[derive(Debug, Clone, Default)]
pub struct OoGroupCatalog {
    /// Defined classes keyed by canonical uppercase external name.
    pub classes_by_ext: BTreeMap<String, OoTypeInfo>,
    /// Defined interfaces keyed by canonical uppercase external name.
    pub interfaces_by_ext: BTreeMap<String, OoTypeInfo>,
    /// Defined `FUNCTION-ID` external names mapped to original function spelling.
    pub functions_by_ext: BTreeMap<String, String>,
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
    fn lookup_property_rec(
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
    fn lookup_method_rec<'a>(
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
    fn collect_ws_rec(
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

/// Binding recorded for an internal `REPOSITORY` symbol in the current compilation unit.
#[derive(Debug, Clone)]
pub enum OoRepoTarget {
    /// Valid `CLASS` binding to `external_name`.
    Class(String),
    /// Valid `INTERFACE` binding to `external_name`.
    Interface(String),
    /// Invalid `CLASS` / `INTERFACE` `REPOSITORY` entry that matched a `FUNCTION` (`syn_oo/0015`).
    WrongFunction(String),
}

/// Per-unit `REPOSITORY` class and interface bindings.
#[derive(Debug, Clone, Default)]
pub struct OoRepoBindings {
    /// Map from canonical internal symbol name to [`OoRepoTarget`].
    pub by_internal: BTreeMap<String, OoRepoTarget>,
}

/// Enclosing method context when lowering statements/expressions inside a `METHOD-ID`.
#[derive(Debug, Clone)]
pub struct OoActiveMethodEnv {
    /// Source class/interface name (`MyBaseClass`).
    pub source_class_name: String,
    /// External class/interface name (`MyClass`).
    pub external_class_name: String,
    /// `Factory` vs `Object` compartment.
    pub compartment: HirOoCompartment,
    /// Ordered external names of immediate parent classes/interfaces.
    pub parent_externals: Vec<String>,
    /// Total number of parents in `INHERITS` (`> 1` triggers `SUPER` ambiguity warning).
    pub parent_count: usize,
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
fn validate_class_modifiers(class_id: &ClassIdClause, sink: &mut DiagnosticSink) {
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
fn extract_class_type_info(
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
fn insert_builtin_factory_methods(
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
fn record_compartment_properties(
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

/// Output method signature and overload maps populated by [`record_compartment_method_sigs`].
type OoMethodSigMaps<'a> = (
    &'a mut BTreeMap<(HirOoCompartment, String), OoMethodSig>,
    &'a mut BTreeMap<(HirOoCompartment, String), Vec<(String, OoMethodSig)>>,
);

/// Extracts and validates all [`MethodUnit`] signatures and ISO-2014 overloads in one compartment.
///
/// # Arguments
///
/// * `method_units` - Compartment [`MethodUnit`] slice.
/// * `comp` - `Factory` vs `Object` compartment.
/// * `cls_strong` - Enclosing `STRONG` `TYPEDEF` canonical names.
/// * `env_triple` - `(is_pre_2014_std, interner, sink)` tuple.
/// * `out_maps` - Mutable `(methods, method_overloads)` pair.
fn record_compartment_method_sigs(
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
fn extract_interface_type_info(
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
fn extract_method_sig(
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

/// Infers `(DataCategory, HirType)` of a `RETURNING` item from AST `LINKAGE SECTION`.
///
/// # Arguments
///
/// * `data` - Method [`DataDivision`].
/// * `rsym` - `RETURNING` item [`SymbolId`].
/// * `interner` - Symbol interner.
fn infer_linkage_item_type(
    data: &DataDivision,
    rsym: SymbolId,
    interner: &SymbolInterner,
) -> (DataCategory, HirType) {
    for entry in &data.linkage {
        if matches!(entry.name, DataEntryName::Named(s) if s == rsym)
            && let Some(res) = try_compile_ast_entry_type(entry, data, interner)
        {
            return res;
        }
    }
    (
        DataCategory::Numeric,
        HirType::BinaryInt {
            byte_width: 8,
            digits: coblang_common::DigitCount::try_new(18)
                .unwrap_or(coblang_common::DigitCount::ONE),
            scale: coblang_common::ScaleFactor::ZERO,
            sign: coblang_hir::Signedness::Signed,
            endian: coblang_hir::BinaryEndianness::Native,
            trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
        },
    )
}

/// Resolves `(DataCategory, HirType)` for a single `LINKAGE` or `TYPEDEF` [`DataEntry`].
///
/// # Arguments
///
/// * `entry` - Candidate [`DataEntry`].
/// * `data` - Enclosing [`DataDivision`] containing any referenced `TYPEDEF` definitions.
/// * `interner` - Symbol interner.
fn try_compile_ast_entry_type(
    entry: &DataEntry,
    data: &DataDivision,
    interner: &SymbolInterner,
) -> Option<(DataCategory, HirType)> {
    if let coblang_syntax::ast::TypeRole::TypeInstance { type_sym, .. } = entry.flags.type_role {
        let target_canon = sym_canon(type_sym, interner);
        for td in data.working_storage.iter().chain(&data.linkage) {
            if matches!(
                td.flags.type_role,
                coblang_syntax::ast::TypeRole::Typedef { .. }
            ) && matches!(td.name, DataEntryName::Named(s) if sym_canon(s, interner) == target_canon)
                && let Some(res) = try_compile_direct_entry_type(td, interner)
            {
                return Some(res);
            }
        }
    }
    try_compile_direct_entry_type(entry, interner)
}

/// Compiles `(DataCategory, HirType)` from a direct `PICTURE` or `USAGE` clause on `entry`.
///
/// # Arguments
///
/// * `entry` - Elementary [`DataEntry`].
/// * `interner` - Symbol interner.
fn try_compile_direct_entry_type(
    entry: &DataEntry,
    interner: &SymbolInterner,
) -> Option<(DataCategory, HirType)> {
    if let Some(coblang_syntax::ast::UsageKind::ObjectReference(cls)) = entry.usage {
        return Some((
            DataCategory::ObjectReference,
            HirType::ObjectRef { class_sym: cls },
        ));
    }
    if let Some((pic_sym, pic_span)) = entry.picture {
        let raw_pic = sym_orig(pic_sym, interner);
        let clauses = crate::ElementaryClauses {
            raw_pic: Some((&raw_pic, pic_span)),
            entry_span: entry.span,
            pic_ctx: PictureContext::default(),
            usage: entry.usage.as_ref(),
            sign_clause: entry.sign,
            justified: entry.justified,
            blank_zero: entry.blank_when_zero,
        };
        let mut dummy_sink = DiagnosticSink::new(WarningPolicy::default(), 16);
        let ty = crate::compile_elementary_type(
            &clauses,
            &DialectConfig::for_dialect(Dialect::Cobol2023),
            &mut dummy_sink,
        );
        return Some((ty.category(), ty));
    }
    if entry.usage.is_some() {
        let clauses = crate::ElementaryClauses {
            raw_pic: None,
            entry_span: entry.span,
            pic_ctx: PictureContext::default(),
            usage: entry.usage.as_ref(),
            sign_clause: entry.sign,
            justified: entry.justified,
            blank_zero: entry.blank_when_zero,
        };
        let mut dummy_sink = DiagnosticSink::new(WarningPolicy::default(), 16);
        let ty = crate::compile_elementary_type(
            &clauses,
            &DialectConfig::for_dialect(Dialect::Cobol2023),
            &mut dummy_sink,
        );
        return Some((ty.category(), ty));
    }
    None
}

/// Maps canonical internal `REPOSITORY` class/interface names to external names.
///
/// # Arguments
///
/// * `env_div` - Unit [`EnvironmentDivision`].
/// * `interner` - Symbol interner.
fn raw_repo_ext_map(
    env_div: &EnvironmentDivision,
    interner: &SymbolInterner,
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let repo = &env_div.configuration.repository;
    for &(int_sym, alias_opt) in repo.classes.iter().chain(repo.interfaces.iter()) {
        let ext_sym = alias_opt.unwrap_or(int_sym);
        map.insert(sym_canon(int_sym, interner), sym_orig(ext_sym, interner));
    }
    map
}

/// Validates `INHERITS` parent list (`CLASS` or `INTERFACE`).
///
/// # Arguments
///
/// * `header_spec` - `(kind_kw, self_name, inherits, spans)` tuple for the `INHERITS` header.
/// * `repo` - Validated unit [`OoRepoBindings`].
/// * `catalog` - Group-wide [`OoGroupCatalog`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_inherits_clause(
    header_spec: (&str, SymbolId, &[SymbolId], &[SourceSpan]),
    repo: &OoRepoBindings,
    catalog: &OoGroupCatalog,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (kind_kw, self_name, inherits, spans) = header_spec;
    let self_canon = sym_canon(self_name, interner);
    let mut seen = BTreeSet::new();
    for (idx, &parent_sym) in inherits.iter().enumerate() {
        let sp = spans.get(idx).copied();
        let p_orig = sym_orig(parent_sym, interner);
        let p_canon = p_orig.to_ascii_uppercase();
        if !seen.insert(p_canon.clone()) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                sp,
                format!("duplicate parent {kind_kw} '{p_orig}'"),
            ));
            continue;
        }
        let in_repo = match repo.by_internal.get(&p_canon) {
            Some(OoRepoTarget::Class(_)) => kind_kw == "CLASS",
            Some(OoRepoTarget::Interface(_)) => kind_kw == "INTERFACE",
            Some(OoRepoTarget::WrongFunction(_)) | None => false,
        };
        let parent_ext = match repo.by_internal.get(&p_canon) {
            Some(OoRepoTarget::Class(e) | OoRepoTarget::Interface(e)) => e.as_str(),
            _ => p_orig.as_str(),
        };
        if kind_kw == "CLASS"
            && catalog
                .classes_by_ext
                .get(&parent_ext.to_ascii_uppercase())
                .is_some_and(|c| c.is_final)
        {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                sp,
                format!("cannot inherit from FINAL CLASS '{p_orig}'"),
            ));
        }
        if p_canon == self_canon || has_inheritance_cycle(&self_canon, parent_ext, catalog) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                sp,
                format!("cyclically inheriting {kind_kw} '{p_orig}'"),
            ));
        }
        if !in_repo {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                sp,
                format!("inherited {kind_kw} '{p_orig}' not found in REPOSITORY paragraph"),
            ));
        }
    }
}

/// Detects whether `candidate_parent` reaches `self_canon` via `INHERITS`.
///
/// # Arguments
///
/// * `self_canon` - Uppercase canonical name of the defining class/interface.
/// * `candidate_parent` - Parent external name to start traversal from.
/// * `catalog` - Group-wide [`OoGroupCatalog`].
fn has_inheritance_cycle(
    self_canon: &str,
    candidate_parent: &str,
    catalog: &OoGroupCatalog,
) -> bool {
    let mut stack = vec![candidate_parent.to_ascii_uppercase()];
    let mut visited = BTreeSet::new();
    while let Some(cur) = stack.pop() {
        if cur == self_canon {
            return true;
        }
        if !visited.insert(cur.clone()) {
            continue;
        }
        if let Some(info) = catalog
            .classes_by_ext
            .get(&cur)
            .or_else(|| catalog.interfaces_by_ext.get(&cur))
        {
            for p in &info.parent_names {
                stack.push(p.to_ascii_uppercase());
            }
        }
    }
    false
}

/// Lowers an OO `CLASS-ID` unit into `module.classes` (`Milestone M20`).
///
/// # Arguments
/// * `cls` - AST [`ClassUnit`].
/// * `module` - Output [`HirModule`].
/// * `env` - Group lowering environment.
///
/// # Errors
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
pub(crate) fn lower_class_unit(
    cls: &ClassUnit,
    module: &mut HirModule,
    env: &mut GroupLowerEnv<'_>,
) -> Result<()> {
    let oo_enabled = oo_supported_in_dialect(env.dialect);
    if !oo_enabled {
        env.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(cls.class_id.span),
            String::from("object-oriented COBOL is not supported"),
        ));
    }
    let repo =
        validate_and_bind_repository(&cls.environment, &env.oo_catalog, env.interner, env.sink);
    for _ in 0..2 {
        validate_inherits_clause(
            (
                "CLASS",
                cls.class_id.name,
                &cls.class_id.inherits,
                &cls.class_id.inherit_spans,
            ),
            &repo,
            &env.oo_catalog,
            env.interner,
            env.sink,
        );
    }

    let ext_sym = cls.class_id.external_alias.unwrap_or(cls.class_id.name);
    let external_name = sym_orig(ext_sym, env.interner);
    let parent_externals: Vec<String> = cls
        .class_id
        .inherits
        .iter()
        .map(
            |&p| match repo.by_internal.get(&sym_canon(p, env.interner)) {
                Some(OoRepoTarget::Class(e)) => e.clone(),
                _ => sym_orig(p, env.interner),
            },
        )
        .collect();
    let implemented_ifaces = if oo_enabled {
        crate::oo_iso2002::validate_class_implements_conformance(
            cls,
            &external_name,
            &repo,
            &env.oo_catalog,
            env.interner,
            env.sink,
        )
    } else {
        Vec::new()
    };

    let all_obj_ws = if oo_enabled {
        env.oo_catalog.collect_object_ws_hierarchy(&external_name)
    } else {
        Vec::new()
    };
    let (instance_byte_size, instance_template_items) =
        solve_instance_template(&all_obj_ws, cls.span, env)?;
    let comp_res = lower_class_compartments(
        cls,
        oo_enabled,
        &external_name,
        &parent_externals,
        &all_obj_ws,
        &repo,
        env,
    );
    let (methods, method_specs) = comp_res?;
    let mut runtime_parents = parent_externals;
    for iface_ext in implemented_ifaces {
        if !runtime_parents
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&iface_ext))
        {
            runtime_parents.push(iface_ext);
        }
    }

    module.classes.push(HirClass {
        name: cls.class_id.name,
        inherits: cls.class_id.inherits.clone(),
        methods,
        oo_spec: oo_enabled.then_some(HirOoClassSpec {
            external_name,
            parent_externals: runtime_parents,
            instance_byte_size,
            instance_template_items,
            method_specs,
        }),
        span: cls.span,
    });
    Ok(())
}

/// Lowers all `FACTORY` and `OBJECT` methods of `cls`.
///
/// # Arguments
///
/// * `cls` - AST [`ClassUnit`].
/// * `oo_enabled` - Whether OO COBOL is enabled in the active dialect.
/// * `external_name` - Class external linkage name.
/// * `parent_externals` - Ordered parent external names.
/// * `all_obj_ws` - Flattened inherited + own `OBJECT` `WORKING-STORAGE` entries.
/// * `repo` - Class-level [`OoRepoBindings`].
/// * `env` - Group lowering environment.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if method lowering fails.
fn lower_class_compartments(
    cls: &ClassUnit,
    oo_enabled: bool,
    external_name: &str,
    parent_externals: &[String],
    all_obj_ws: &[DataEntry],
    repo: &OoRepoBindings,
    env: &mut GroupLowerEnv<'_>,
) -> Result<(Vec<HirProgram>, Vec<HirOoMethodSpec>)> {
    let source_class_name = sym_orig(cls.class_id.name, env.interner);
    let mut methods = Vec::new();
    let mut method_specs = Vec::new();
    let mut seen_base = BTreeSet::new();
    let mut cls_strong = BTreeSet::new();

    if let Some(fac) = &cls.factory {
        cls_strong = crate::typecheck::collect_data_division_strong_typedefs(
            &fac.data,
            &cls_strong,
            env.interner,
        );
        for m in &fac.methods {
            let m_env = OoActiveMethodEnv {
                source_class_name: source_class_name.clone(),
                external_class_name: external_name.to_owned(),
                compartment: HirOoCompartment::Factory,
                parent_externals: parent_externals.to_vec(),
                parent_count: cls.class_id.inherits.len(),
            };
            let m_res = lower_one_oo_method(
                m,
                &cls.environment,
                oo_enabled.then_some(&fac.data.working_storage),
                None,
                repo,
                m_env,
                env,
            );
            let mut prog = m_res?;
            let idx = methods.len();
            let ret_len = promote_oo_method_returning(&mut prog, oo_enabled);
            push_oo_method_overload_specs(
                m,
                HirOoCompartment::Factory,
                &cls_strong,
                (idx, ret_len),
                &mut seen_base,
                &mut method_specs,
                env.interner,
            );
            methods.push(prog);
        }
    }

    if let Some(obj) = &cls.object {
        cls_strong = crate::typecheck::collect_data_division_strong_typedefs(
            &obj.data,
            &cls_strong,
            env.interner,
        );
        for m in &obj.methods {
            let m_env = OoActiveMethodEnv {
                source_class_name: source_class_name.clone(),
                external_class_name: external_name.to_owned(),
                compartment: HirOoCompartment::Object,
                parent_externals: parent_externals.to_vec(),
                parent_count: cls.class_id.inherits.len(),
            };
            let m_res = lower_one_oo_method(
                m,
                &cls.environment,
                None,
                oo_enabled.then_some(all_obj_ws),
                repo,
                m_env,
                env,
            );
            let mut prog = m_res?;
            let idx = methods.len();
            let ret_len = promote_oo_method_returning(&mut prog, oo_enabled);
            push_oo_method_overload_specs(
                m,
                HirOoCompartment::Object,
                &cls_strong,
                (idx, ret_len),
                &mut seen_base,
                &mut method_specs,
                env.interner,
            );
            methods.push(prog);
        }
    }
    Ok((methods, method_specs))
}

/// Appends both the overload-mangled `__OVL__` vtable spec and (for the primary overload) the plain method name spec.
///
/// # Arguments
///
/// * `m` - Lowered [`MethodUnit`].
/// * `comp` - `Factory` vs `Object` compartment.
/// * `cls_strong` - Enclosing compartment `STRONG` `TYPEDEF` canonical names.
/// * `idx_and_ret` - `(method_index, return_byte_len)` tuple.
/// * `seen_base` - Already-registered `(compartment, UPPER_METHOD_NAME)` set.
/// * `method_specs` - Output [`HirOoMethodSpec`] vector.
/// * `interner` - Shared [`SymbolInterner`].
fn push_oo_method_overload_specs(
    m: &MethodUnit,
    comp: HirOoCompartment,
    cls_strong: &BTreeSet<String>,
    idx_and_ret: (usize, u32),
    seen_base: &mut BTreeSet<(HirOoCompartment, String)>,
    method_specs: &mut Vec<HirOoMethodSpec>,
    interner: &SymbolInterner,
) {
    let (idx, ret_len) = idx_and_ret;
    let base_ext = resolve_method_ext_name(m, interner);
    let (m_canon, sig) = extract_method_sig(m, comp, cls_strong, interner);
    let sig_tag = crate::cobol2014::encode_oo_param_sig_tag(&sig, interner);
    let ovl_name = format!("{m_canon}__OVL__{sig_tag}");
    method_specs.push(HirOoMethodSpec {
        compartment: comp,
        method_name: ovl_name,
        method_index: idx,
        return_byte_len: ret_len,
    });
    if seen_base.insert((comp, m_canon)) {
        method_specs.push(HirOoMethodSpec {
            compartment: comp,
            method_name: base_ext,
            method_index: idx,
            return_byte_len: ret_len,
        });
    }
}

/// Lowers an OO `INTERFACE-ID` unit into `module.classes` (`Milestone M20`).
///
/// # Arguments
/// * `iface` - AST [`InterfaceUnit`].
/// * `module` - Output [`HirModule`].
/// * `env` - Group lowering environment.
///
/// # Errors
/// Returns [`coblang_common::CoblangError`] if symbol interning fails.
pub(crate) fn lower_interface_unit(
    iface: &InterfaceUnit,
    module: &mut HirModule,
    env: &mut GroupLowerEnv<'_>,
) -> Result<()> {
    if !oo_supported_in_dialect(env.dialect) {
        env.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(iface.interface_id.span),
            String::from("object-oriented COBOL (INTERFACE) is not supported"),
        ));
    }
    let repo =
        validate_and_bind_repository(&iface.environment, &env.oo_catalog, env.interner, env.sink);
    validate_inherits_clause(
        (
            "INTERFACE",
            iface.interface_id.name,
            &iface.interface_id.inherits,
            &iface.interface_id.inherit_spans,
        ),
        &repo,
        &env.oo_catalog,
        env.interner,
        env.sink,
    );

    let source_name = sym_orig(iface.interface_id.name, env.interner);
    let ext_sym = iface
        .interface_id
        .external_alias
        .unwrap_or(iface.interface_id.name);
    let ext_name = sym_orig(ext_sym, env.interner);

    let mut methods = Vec::new();
    for m in &iface.methods {
        let m_env = OoActiveMethodEnv {
            source_class_name: source_name.clone(),
            external_class_name: ext_name.clone(),
            compartment: HirOoCompartment::Object,
            parent_externals: Vec::new(),
            parent_count: iface.interface_id.inherits.len(),
        };
        let prog = lower_one_oo_method(m, &iface.environment, None, None, &repo, m_env, env)?;
        methods.push(prog);
    }
    module.classes.push(HirClass {
        name: iface.interface_id.name,
        inherits: iface.interface_id.inherits.clone(),
        methods,
        oo_spec: None,
        span: iface.span,
    });
    Ok(())
}

/// Solves a standalone layout for `OBJECT` `WORKING-STORAGE` to obtain instance byte size & initial `VALUE`s.
///
/// # Arguments
///
/// * `obj_ws` - Flattened `OBJECT` `WORKING-STORAGE` entries.
/// * `span` - Class span.
/// * `env` - Group lowering environment.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if template unit lowering fails.
fn solve_instance_template(
    obj_ws: &[DataEntry],
    span: SourceSpan,
    env: &mut GroupLowerEnv<'_>,
) -> Result<(u32, Vec<HirDataItem>)> {
    if obj_ws.is_empty() {
        return Ok((8, Vec::new()));
    }
    let mut dd = DataDivision::default();
    let self_sym = env.interner.intern("__OO_INSTANCE_TEMPLATE")?;
    dd.working_storage =
        wrap_entries_under_group(self_sym, ResidencyKind::AutomaticOrStatic, obj_ws, span);
    let empty_env = EnvironmentDivision::default();
    let empty_proc = ProcedureDivision::default();
    let parts = UnitAstSlice {
        name: self_sym,
        attrs: ProgramAttributes {
            common: CommonVisibility::PrivateToParent,
            initial: InitialState::Initial,
            recursive: Recursivity::NonRecursive,
            prototype: PrototypeKind::Concrete,
        },
        default_rounded: None,
        arithmetic_mode: None,
        env: &empty_env,
        data: &dd,
        proc_div: &empty_proc,
        span,
    };
    let prog = lower_unit_parts(&parts, None, env)?;
    let total = prog
        .data_items
        .iter()
        .find(|i| i.name == Some(self_sym))
        .map_or(8, |i| i.total_byte_size.max(8));
    Ok((total, prog.data_items))
}

/// Wraps compartment `01`/`77` entries under a synthesized `01` group (`AutomaticOrStatic` or `Based`).
///
/// # Arguments
///
/// * `group_sym` - Synthesized `01` group [`SymbolId`].
/// * `residency` - [`ResidencyKind`] (`AutomaticOrStatic` or `Based`).
/// * `entries` - Subordinate `DATA DIVISION` entries.
/// * `span` - Synthetic group span.
fn wrap_entries_under_group(
    group_sym: SymbolId,
    residency: ResidencyKind,
    entries: &[DataEntry],
    span: SourceSpan,
) -> Vec<DataEntry> {
    let mut typedefs = Vec::new();
    let mut storage_entries = Vec::with_capacity(entries.len());
    let mut idx = 0_usize;
    while let Some(e) = entries.get(idx) {
        if matches!(
            e.flags.type_role,
            coblang_syntax::ast::TypeRole::Typedef { .. }
        ) {
            let root_lvl = e.level.as_u8();
            typedefs.push(e.clone());
            idx += 1;
            while let Some(sub) = entries.get(idx) {
                match sub.level {
                    LevelNumber::Condition88 | LevelNumber::Constant78 => {
                        typedefs.push(sub.clone());
                        idx += 1;
                    }
                    LevelNumber::Hierarchy(l) if root_lvl == 1 && l > root_lvl => {
                        typedefs.push(sub.clone());
                        idx += 1;
                    }
                    _ => break,
                }
            }
        } else {
            storage_entries.push(e);
            idx += 1;
        }
    }
    let mut out = Vec::with_capacity(entries.len() + 1);
    out.extend(typedefs);
    out.push(DataEntry {
        level: LevelNumber::Hierarchy(1),
        name: DataEntryName::Named(group_sym),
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
        flags: StorageLinkageFlags {
            residency,
            ..StorageLinkageFlags::default()
        },
        clause_counts: DataClauseCounts::default(),
        span,
    });
    for e in storage_entries {
        let mut cloned = e.clone();
        let raw_lvl = e.level.as_u8();
        if raw_lvl == 77 || raw_lvl == 1 {
            cloned.level = LevelNumber::Hierarchy(2);
        } else if (2..49).contains(&raw_lvl) {
            cloned.level = LevelNumber::Hierarchy(raw_lvl + 1);
        }
        out.push(cloned);
    }
    out
}

/// Lowers a single `METHOD-ID` inside a class or interface.
///
/// # Arguments
///
/// * `m` - AST [`MethodUnit`].
/// * `class_env` - Enclosing class/interface [`EnvironmentDivision`].
/// * `factory_ws` - Optional `FACTORY` `WORKING-STORAGE` entries.
/// * `object_ws` - Optional `OBJECT` `WORKING-STORAGE` entries.
/// * `class_repo` - Enclosing [`OoRepoBindings`].
/// * `m_env` - Active [`OoActiveMethodEnv`].
/// * `env` - Group lowering environment.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if symbol interning or unit lowering fails.
fn lower_one_oo_method(
    m: &MethodUnit,
    class_env: &EnvironmentDivision,
    factory_ws: Option<&[DataEntry]>,
    object_ws: Option<&[DataEntry]>,
    class_repo: &OoRepoBindings,
    m_env: OoActiveMethodEnv,
    env: &mut GroupLowerEnv<'_>,
) -> Result<HirProgram> {
    let mut merged_data = m.data.clone();
    let mut self_based_sym = None;

    if let Some(fws) = factory_ws
        && !fws.is_empty()
    {
        let mut ext_entries = Vec::with_capacity(fws.len());
        for item in fws {
            let mut cloned = item.clone();
            if matches!(item.level.as_u8(), 1 | 77)
                && !matches!(
                    item.flags.type_role,
                    coblang_syntax::ast::TypeRole::Typedef { .. }
                )
                && let DataEntryName::Named(nm) = item.name
            {
                let ext_tag = format!(
                    "__OO_FAC_{}_{}",
                    m_env.external_class_name,
                    sym_canon(nm, env.interner)
                );
                let alias_sym = env.interner.intern(&ext_tag)?;
                cloned.flags.external = ExternalLinkage::External(Some(alias_sym));
            }
            ext_entries.push(cloned);
        }
        ext_entries.append(&mut merged_data.working_storage);
        merged_data.working_storage = ext_entries;
    }

    if let Some(ows) = object_ws
        && !ows.is_empty()
    {
        let bsym = env.interner.intern("__OO_INSTANCE_SELF")?;
        self_based_sym = Some(bsym);
        let mut wrapped = wrap_entries_under_group(bsym, ResidencyKind::Based, ows, m.span);
        wrapped.append(&mut merged_data.working_storage);
        merged_data.working_storage = wrapped;
    }

    let mut effective_repo = class_repo.clone();
    if !m.environment.configuration.repository.classes.is_empty()
        || !m.environment.configuration.repository.interfaces.is_empty()
    {
        let m_repo =
            validate_and_bind_repository(&m.environment, &env.oo_catalog, env.interner, env.sink);
        for (k, v) in m_repo.by_internal {
            let _ignored = effective_repo.by_internal.insert(k, v);
        }
    }

    let mut merged_env = m.environment.clone();
    if merged_env.configuration.repository.classes.is_empty()
        && merged_env.configuration.repository.interfaces.is_empty()
    {
        merged_env.configuration.repository = class_env.configuration.repository.clone();
    }

    let prev_repo = env.active_oo_repo.replace(effective_repo);
    let prev_method = env.active_oo_method.replace(m_env);

    let parts = UnitAstSlice {
        name: m.method_id.name,
        attrs: ProgramAttributes {
            common: CommonVisibility::PrivateToParent,
            initial: InitialState::Initial,
            recursive: Recursivity::Recursive,
            prototype: PrototypeKind::Concrete,
        },
        default_rounded: None,
        arithmetic_mode: None,
        env: &merged_env,
        data: &merged_data,
        proc_div: &m.procedure,
        span: m.span,
    };
    let mut prog = lower_unit_parts(&parts, None, env)?;

    env.active_oo_repo = prev_repo;
    env.active_oo_method = prev_method;
    finalize_lowered_oo_method(&mut prog, m, self_based_sym, env.sink);

    Ok(prog)
}

/// Validates `RETURNING` linkage placement and prepends `OoBindSelfStorage` on a lowered OO method.
///
/// # Arguments
///
/// * `prog` - Lowered method [`HirProgram`] updated in place.
/// * `m` - Source [`MethodUnit`] AST.
/// * `self_based_sym` - Optional synthesized `__OO_INSTANCE_SELF` symbol.
/// * `sink` - Diagnostic sink.
fn finalize_lowered_oo_method(
    prog: &mut HirProgram,
    m: &MethodUnit,
    self_based_sym: Option<SymbolId>,
    sink: &mut DiagnosticSink,
) {
    if let Some(ret_id) = prog.returning_item {
        for ret_item in prog
            .data_items
            .iter()
            .skip(ret_id.as_u32() as usize)
            .take(1)
        {
            if ret_item.section != HirStorageSection::Linkage {
                let hdr_sp = m.procedure.span.unwrap_or(m.span);
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(hdr_sp),
                    String::from("RETURNING item is not defined in LINKAGE SECTION"),
                ));
            }
        }
    }

    if let Some(bsym) = self_based_sym {
        for root_item in prog
            .data_items
            .iter()
            .filter(|i| i.name == Some(bsym))
            .take(1)
        {
            prog.entry_statements.insert(
                0,
                HirStmt::M20(Box::new(HirM20Stmt::OoBindSelfStorage {
                    based_root: root_item.id,
                    span: m.span,
                })),
            );
        }
    }
}

/// Computes `RETURNING` byte size and binds `returning_item` as a trailing `LINKAGE` parameter on OO methods.
///
/// # Arguments
///
/// * `prog` - Lowered method [`HirProgram`].
/// * `oo_enabled` - Whether OO COBOL is enabled in the active dialect.
fn promote_oo_method_returning(prog: &mut HirProgram, oo_enabled: bool) -> u32 {
    let Some(ret_id) = prog.returning_item else {
        return 0;
    };
    let Some(item) = prog.data_items.get(ret_id.as_u32() as usize) else {
        return 0;
    };
    let len = item.total_byte_size;
    if oo_enabled && item.section == HirStorageSection::Linkage {
        prog.using_params.push(coblang_hir::HirUsingParam {
            source: coblang_hir::HirParamSource::Using,
            mode: coblang_hir::HirPassingMode::ByReference,
            optionality: coblang_hir::HirParamOptionality::Optional,
            length_mode: coblang_hir::HirParamLengthMode::Fixed,
            item: ret_id,
            span: prog.span,
        });
        prog.returning_item = None;
    }
    len
}

/// Resolves the external method name of `m`.
///
/// # Arguments
///
/// * `m` - AST [`MethodUnit`].
/// * `interner` - Symbol interner.
fn resolve_method_ext_name(m: &MethodUnit, interner: &SymbolInterner) -> String {
    let ext_sym = m.method_id.external_alias.unwrap_or(m.method_id.name);
    match m.method_id.property_role {
        MethodPropertyRole::StandardMethod => sym_orig(ext_sym, interner),
        MethodPropertyRole::GetProperty => format!("__GET_{}", sym_canon(ext_sym, interner)),
        MethodPropertyRole::SetProperty => format!("__SET_{}", sym_canon(ext_sym, interner)),
    }
}

/// Intercepts `SELF` and `SUPER` data references inside [`crate::lower_hir::lower_expr_with_cat`].
///
/// # Arguments
/// * `dref` - AST [`DataRef`].
/// * `ctx` - Unit lowering context.
pub(crate) fn try_lower_self_or_super_data(
    dref: &DataRef,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<(HirExpr, DataCategory)> {
    if !dref.name.qualifiers.is_empty()
        || !dref.subscripts.is_empty()
        || dref.refmod.is_some()
        || dref.modifier != DataRefModifier::Plain
    {
        return None;
    }
    let word = ctx.interner.resolve_canonical(dref.name.base).unwrap_or("");
    if word != "SELF" && word != "SUPER" {
        return None;
    }
    if ctx.oo_method.is_some() {
        if word == "SUPER" {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                String::from("SUPER may only be used as the receiver of an INVOKE statement"),
            ));
        }
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(dref.span),
            format!("use of {word} outside of METHOD definition"),
        ));
    }
    Some((
        HirExpr::M20(Box::new(HirM20Expr::OoSelf { span: dref.span })),
        DataCategory::ObjectReference,
    ))
}

/// Emits an invalid `DISPLAY` operand error when an `OBJECT REFERENCE` or `SELF` is displayed.
///
/// # Arguments
/// * `op` - Displayed AST [`Expr`].
/// * `ctx` - Unit lowering context.
pub(crate) fn emit_invalid_display_object_ref(op: &Expr, ctx: &mut UnitLowerCtx<'_>) {
    let label = ctx.oo_method.map_or_else(
        || String::from("OBJECT REFERENCE"),
        |menv| menv.source_class_name.clone(),
    );
    ctx.sink.emit(Diagnostic::error(
        DiagnosticCode::E0008TypeMismatch,
        Some(op.span()),
        format!("'{label}' is an invalid type for DISPLAY operand"),
    ));
}

/// Lowers `Stmt::Invoke` into [`HirStmt::M20`] (`HirM20Stmt::OoInvoke`).
///
/// # Arguments
/// * `receiver` - Receiver AST expression.
/// * `method` - Method name expression.
/// * `args` - `USING` arguments.
/// * `returning` - Optional `RETURNING` target.
/// * `span` - Statement span.
/// * `out` - Output HIR statements.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_invoke_stmt(
    receiver: &Expr,
    method: &Expr,
    args: &[CallArg],
    returning: Option<&DataRef>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some((hir_recv, target_class, pref_comp)) = resolve_oo_receiver(receiver, ctx) else {
        let _ignored = lower_expr_with_cat(method, ctx);
        for a in args {
            if let CallArg::Value { expr, .. } = a {
                let _ignored = lower_expr_with_cat(expr, ctx);
            }
        }
        if let Some(r) = returning {
            let _ignored = resolve_place(r, ctx);
        }
        return;
    };

    let (mut m_hir, _) = lower_expr_with_cat(method, ctx);
    let mut lowered_args = lower_oo_call_args(args, ctx);
    let ret_place = returning.and_then(|r| resolve_place(r, ctx));

    let mut eff_m_canon = extract_literal_method_canon(method, ctx.interner);
    rewrite_invoke_property_setter(
        &mut eff_m_canon,
        &mut m_hir,
        target_class.as_deref(),
        pref_comp,
        span,
        ctx,
    );

    if let Some(cls_ext) = &target_class
        && let Some(m_canon) = eff_m_canon
    {
        if m_canon == "NEW"
            && ctx
                .oo_catalog
                .classes_by_ext
                .get(&cls_ext.to_ascii_uppercase())
                .is_some_and(|c| c.is_abstract)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("cannot instantiate ABSTRACT CLASS '{cls_ext}'"),
            ));
        }
        if let Some((dispatch_name, sig)) = crate::cobol2014::resolve_best_oo_method_overload(
            (cls_ext, &m_canon),
            pref_comp,
            args,
            &lowered_args,
            span,
            ctx,
        ) {
            m_hir = HirExpr::Const {
                value: coblang_hir::HirConstValue::Bytes(dispatch_name.into_bytes()),
                span,
            };
            validate_oo_call_args(sig, args, span, ctx.sink);
            validate_oo_arg_and_return_types(
                sig,
                (cls_ext, &m_canon),
                args,
                &lowered_args,
                (returning, ret_place.as_ref()),
                span,
                ctx,
            );
            coerce_oo_by_content_args_to_formal_types(
                &sig.param_types,
                &mut lowered_args,
                span,
                out,
                ctx,
            );
            if sig.has_returning && returning.is_none() {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    Some(span),
                    String::from("expecting a RETURNING item, but none provided"),
                ));
            }
        }
    }

    out.push(HirStmt::M20(Box::new(HirM20Stmt::OoInvoke(Box::new(
        HirOoInvokeStmt {
            receiver: hir_recv,
            method_name: m_hir,
            args: lowered_args,
            returning: ret_place,
            span,
        },
    )))));
}

/// Rewrites `__PROP_SET__:<PROP>` method markers into `__SET_<PROP>` while diagnosing `WITH NO SET` properties.
///
/// # Arguments
///
/// * `eff_m_canon` - Mutable canonical uppercase method name.
/// * `m_hir` - Mutable lowered method-name [`HirExpr`].
/// * `target_cls` - Optional static receiver class external name.
/// * `pref_comp` - Preferred OO compartment.
/// * `span` - Statement span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn rewrite_invoke_property_setter(
    eff_m_canon: &mut Option<String>,
    m_hir: &mut HirExpr,
    target_cls: Option<&str>,
    pref_comp: Option<HirOoCompartment>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(raw_mc) = eff_m_canon.clone() else {
        return;
    };
    let Some(prop_canon) = raw_mc.strip_prefix("__PROP_SET__:") else {
        return;
    };
    if let Some(cls_ext) = target_cls
        && ctx
            .oo_catalog
            .lookup_property_access(cls_ext, prop_canon, pref_comp)
            == Some(coblang_syntax::ast::DataPropertyAccess::GetOnly)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("property '{prop_canon}' specifies WITH NO SET"),
        ));
    }
    let setter_name = format!("__SET_{prop_canon}");
    *m_hir = HirExpr::Const {
        value: coblang_hir::HirConstValue::Bytes(setter_name.clone().into_bytes()),
        span,
    };
    *eff_m_canon = Some(setter_name);
}

/// Formats `BY CONTENT` `INVOKE` arguments (including `MOVE val TO obj::prop`) into temporary formal-typed places.
///
/// # Arguments
///
/// * `param_types` - Target method's formal `USING` [`HirType`] slice.
/// * `lowered_args` - Lowered [`HirCallArg`] vector updated in place.
/// * `span` - Invocation span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn coerce_oo_by_content_args_to_formal_types(
    param_types: &[HirType],
    lowered_args: &mut [HirCallArg],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    for (idx, arg) in lowered_args.iter_mut().enumerate() {
        let HirCallArg::ByContent(src_expr) = arg else {
            continue;
        };
        let Some(formal_ty) = param_types.get(idx) else {
            continue;
        };
        let tmp_pl = crate::m8_flow::alloc_temp_place(formal_ty.clone(), span, ctx);
        let src_taken = src_expr.clone();
        if matches!(formal_ty, HirType::ObjectRef { .. }) {
            out.push(HirStmt::M20(Box::new(HirM20Stmt::OoSetRef(Box::new((
                tmp_pl.clone(),
                src_taken,
                span,
            ))))));
        } else {
            out.push(HirStmt::Move {
                src: src_taken,
                dst: tmp_pl.clone(),
                span,
            });
        }
        *arg = HirCallArg::ByReference(tmp_pl);
    }
}

/// Lowers `Expr::InlineInvoke` (`receiver :: "method" (args...)`) into [`HirExpr::M20`].
///
/// # Arguments
/// * `receiver` - Receiver AST expression.
/// * `method` - Method [`SymbolId`].
/// * `args` - Invocation arguments.
/// * `span` - Expression span.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_inline_invoke_expr(
    receiver: &Expr,
    method: SymbolId,
    args: &[CallArg],
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    let default_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: coblang_common::DigitCount::try_new(18).unwrap_or(coblang_common::DigitCount::ONE),
        scale: coblang_common::ScaleFactor::ZERO,
        sign: coblang_hir::Signedness::Signed,
        endian: coblang_hir::BinaryEndianness::Native,
        trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
    };
    let Some((hir_recv, target_class, pref_comp)) = resolve_oo_receiver(receiver, ctx) else {
        let _ignored = lower_oo_call_args(args, ctx);
        return (
            HirExpr::M20(Box::new(HirM20Expr::OoSelf { span })),
            DataCategory::Numeric,
        );
    };

    let lowered_args = lower_oo_call_args(args, ctx);
    let (m_canon, mut emit_name) = resolve_inline_method_or_property_getter(
        method,
        args.is_empty(),
        target_class.as_deref(),
        pref_comp,
        span,
        ctx,
    );

    let mut ret_cat = DataCategory::Numeric;
    let mut ret_ty = default_ty;
    if let Some(cls_ext) = &target_class {
        if m_canon == "NEW"
            && ctx
                .oo_catalog
                .classes_by_ext
                .get(&cls_ext.to_ascii_uppercase())
                .is_some_and(|c| c.is_abstract)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("cannot instantiate ABSTRACT CLASS '{cls_ext}'"),
            ));
        }
        if let Some((dispatch_name, sig)) = resolve_inline_overload_or_getter(
            (cls_ext, &m_canon, &emit_name),
            pref_comp,
            args,
            &lowered_args,
            span,
            ctx,
        ) {
            emit_name = dispatch_name;
            validate_oo_call_args(sig, args, span, ctx.sink);
            validate_oo_arg_and_return_types(
                sig,
                (cls_ext, &m_canon),
                args,
                &lowered_args,
                (None, None),
                span,
                ctx,
            );
            if sig.has_returning {
                ret_cat = sig.return_cat;
                ret_ty = sig.return_ty.clone();
            } else {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    Some(span),
                    String::from("invalid inline invocation of a method with no RETURNING"),
                ));
            }
        }
    }

    let method_name = HirExpr::Const {
        value: coblang_hir::HirConstValue::Bytes(emit_name.into_bytes()),
        span,
    };
    (
        HirExpr::M20(Box::new(HirM20Expr::OoInlineInvoke(Box::new(
            HirOoInlineInvokeExpr {
                receiver: hir_recv,
                method_name,
                args: lowered_args,
                return_ty: ret_ty,
                span,
            },
        )))),
        ret_cat,
    )
}

/// Resolves the best-matching overload or `__GET_<PROP>` getter signature for an inline `obj::name(...)` invocation.
///
/// # Arguments
///
/// * `names` - `(cls_ext, m_canon, emit_name)` triple.
/// * `pref_comp` - Preferred OO compartment.
/// * `args` - AST [`CallArg`] slice.
/// * `lowered_args` - Lowered [`HirCallArg`] slice.
/// * `span` - Expression span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn resolve_inline_overload_or_getter<'a>(
    names: (&str, &str, &str),
    pref_comp: Option<HirOoCompartment>,
    args: &[CallArg],
    lowered_args: &[HirCallArg],
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'a>,
) -> Option<(String, &'a OoMethodSig)> {
    let (cls_ext, _m_canon, emit_name) = names;
    let emit_upper = emit_name.to_ascii_uppercase();
    crate::cobol2014::resolve_best_oo_method_overload(
        (cls_ext, &emit_upper),
        pref_comp,
        args,
        lowered_args,
        span,
        ctx,
    )
}

/// Resolves an inline `obj::name` selector to either a regular method or a `__GET_<NAME>` property accessor.
///
/// # Arguments
///
/// * `method` - Selector [`SymbolId`].
/// * `no_args` - `true` when zero arguments were supplied.
/// * `target_cls` - Optional static receiver class external name.
/// * `pref_comp` - Preferred OO compartment.
/// * `span` - Expression span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn resolve_inline_method_or_property_getter(
    method: SymbolId,
    no_args: bool,
    target_cls: Option<&str>,
    pref_comp: Option<HirOoCompartment>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (String, String) {
    let m_orig = sym_orig(method, ctx.interner);
    let mut m_canon = m_orig.to_ascii_uppercase();
    let mut emit_name = m_orig;
    if no_args
        && let Some(cls_ext) = target_cls
        && ctx
            .oo_catalog
            .lookup_method(cls_ext, &m_canon, pref_comp)
            .is_none()
    {
        let getter = format!("__GET_{m_canon}");
        if ctx
            .oo_catalog
            .lookup_method(cls_ext, &getter, pref_comp)
            .is_some()
        {
            emit_name.clone_from(&getter);
            m_canon = getter;
        } else if ctx
            .oo_catalog
            .lookup_property_access(cls_ext, &m_canon, pref_comp)
            == Some(coblang_syntax::ast::DataPropertyAccess::SetOnly)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("property '{m_canon}' specifies WITH NO GET"),
            ));
        }
    }
    (m_canon, emit_name)
}

/// Resolved `(HirOoReceiver, optional_ext_class, optional_compartment)` triple.
type ResolvedOoReceiver = (HirOoReceiver, Option<String>, Option<HirOoCompartment>);

/// Resolves a plain `SELF`, `SUPER`, or `REPOSITORY` class identifier receiver if matched.
///
/// # Arguments
///
/// * `dref` - Unqualified plain [`DataRef`].
/// * `ctx` - Unit lowering context.
fn try_resolve_plain_oo_word(
    dref: &DataRef,
    ctx: &mut UnitLowerCtx<'_>,
) -> ControlFlow<Option<ResolvedOoReceiver>> {
    let word = sym_canon(dref.name.base, ctx.interner);
    if word == "SELF" {
        if let Some(menv) = ctx.oo_method {
            return ControlFlow::Break(Some((
                HirOoReceiver::SelfRef,
                Some(menv.external_class_name.clone()),
                Some(menv.compartment),
            )));
        }
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(dref.span),
            String::from("use of SELF outside of METHOD definition"),
        ));
        let cls = ctx
            .oo_catalog
            .classes_by_ext
            .values()
            .next()
            .map(|c| c.external_name.clone());
        return ControlFlow::Break(Some((HirOoReceiver::SelfRef, cls, None)));
    }
    if word == "SUPER" {
        let Some(menv) = ctx.oo_method else {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(dref.span),
                String::from("use of SUPER outside of METHOD definition"),
            ));
            return ControlFlow::Break(None);
        };
        if menv.parent_count > 1 {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::CallParams,
                Some(dref.span),
                String::from(
                    "use of SUPER in CLASS or INTERFACE with multiple inheritance may be ambiguous",
                ),
            ));
        }
        let p_ext = menv.parent_externals.first().cloned().unwrap_or_default();
        let target_cls = (!p_ext.is_empty()).then(|| p_ext.clone());
        return ControlFlow::Break(Some((
            HirOoReceiver::SuperRef {
                parent_external: p_ext,
            },
            target_cls,
            Some(menv.compartment),
        )));
    }
    if ctx
        .symtab
        .resolve_symbol_silent(ctx.scope, dref.name.base, &[])
        .is_none()
    {
        if let Some(target) = ctx.oo_repo.by_internal.get(&word) {
            return match target {
                OoRepoTarget::WrongFunction(fn_orig) => {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(dref.span),
                        format!("CLASS or INTERFACE expected (got FUNCTION '{fn_orig}')"),
                    ));
                    ControlFlow::Break(None)
                }
                OoRepoTarget::Class(ext) | OoRepoTarget::Interface(ext) => {
                    ControlFlow::Break(Some((
                        HirOoReceiver::FactoryClass(ext.clone()),
                        Some(ext.clone()),
                        Some(HirOoCompartment::Factory),
                    )))
                }
            };
        }
        if let Some(info) = ctx.oo_catalog.classes_by_ext.get(&word) {
            return ControlFlow::Break(Some((
                HirOoReceiver::FactoryClass(info.external_name.clone()),
                Some(info.external_name.clone()),
                Some(HirOoCompartment::Factory),
            )));
        }
    }
    ControlFlow::Continue(())
}

/// Resolves an OO receiver expression into `(HirOoReceiver, optional_ext_class, optional_compartment)`.
///
/// # Arguments
///
/// * `receiver` - Receiver AST expression.
/// * `ctx` - Unit lowering context.
fn resolve_oo_receiver(receiver: &Expr, ctx: &mut UnitLowerCtx<'_>) -> Option<ResolvedOoReceiver> {
    if let Expr::Data(dref) = receiver
        && dref.name.qualifiers.is_empty()
        && dref.subscripts.is_empty()
        && dref.refmod.is_none()
        && dref.modifier == DataRefModifier::Plain
        && let ControlFlow::Break(outcome) = try_resolve_plain_oo_word(dref, ctx)
    {
        return outcome;
    }

    let (r_hir, _) = lower_expr_with_cat(receiver, ctx);
    let mut target_cls = None;
    let mut pref_comp = None;
    if let HirExpr::Place(pl) = &r_hir {
        if ctx.layout.obj_ref_modifiers.get(&pl.item).is_some_and(|m| {
            m.compartment == coblang_syntax::ast::ObjectRefTargetCompartment::FactoryOf
        }) {
            pref_comp = Some(HirOoCompartment::Factory);
        }
        if let HirType::ObjectRef {
            class_sym: Some(csym),
        } = pl.effective_ty
        {
            let c_canon = sym_canon(csym, ctx.interner);
            if c_canon == "ACTIVE-CLASS" {
                target_cls = ctx.oo_method.map(|m| m.external_class_name.clone());
            } else if let Some(target) = ctx.oo_repo.by_internal.get(&c_canon) {
                match target {
                    OoRepoTarget::WrongFunction(fn_orig) => {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0008TypeMismatch,
                            Some(receiver.span()),
                            format!("CLASS or INTERFACE expected (got FUNCTION '{fn_orig}')"),
                        ));
                        return None;
                    }
                    OoRepoTarget::Class(ext) | OoRepoTarget::Interface(ext) => {
                        target_cls = Some(ext.clone());
                    }
                }
            } else {
                target_cls = Some(sym_orig(csym, ctx.interner));
            }
        }
    }
    Some((HirOoReceiver::ObjectExpr(r_hir), target_cls, pref_comp))
}

/// Validates OO call arguments against [`OoMethodSig`].
///
/// # Arguments
///
/// * `sig` - Resolved target [`OoMethodSig`].
/// * `args` - Supplied call arguments.
/// * `call_span` - Invocation statement/expression span.
/// * `sink` - Diagnostic sink.
fn validate_oo_call_args(
    sig: &OoMethodSig,
    args: &[CallArg],
    call_span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    for (idx, &is_opt) in sig.param_optional.iter().enumerate() {
        if !is_opt {
            match args.get(idx) {
                None => sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    Some(call_span),
                    format!("argument #{} is not optional", idx + 1),
                )),
                Some(CallArg::Omitted(sp)) => sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    Some(*sp),
                    format!("argument #{} is not optional", idx + 1),
                )),
                Some(CallArg::Value { .. }) => {}
            }
        }
    }
    if args.len() > sig.param_optional.len() {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::CallParams,
            Some(call_span),
            format!(
                "expecting up to {} arguments, but found {}",
                sig.param_optional.len(),
                args.len()
            ),
        ));
    }
}

/// Validates nominal `STRONG` `TYPEDEF`s and `OBJECT REFERENCE` modifiers on `INVOKE` `USING` and `RETURNING` items.
///
/// # Arguments
///
/// * `sig` - Target [`OoMethodSig`].
/// * `cls_and_meth` - `(receiver_class_ext, method_canon)` pair.
/// * `ast_args` - AST [`CallArg`] slice.
/// * `hir_args` - Lowered [`HirCallArg`] slice.
/// * `ret_pair` - `(ast_ret_dref, hir_ret_place)` pair.
/// * `span` - Statement/expression span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
fn validate_oo_arg_and_return_types(
    sig: &OoMethodSig,
    cls_and_meth: (&str, &str),
    ast_args: &[CallArg],
    hir_args: &[HirCallArg],
    ret_pair: (Option<&DataRef>, Option<&coblang_hir::HirPlace>),
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (cls_ext, m_canon) = cls_and_meth;
    for (idx, (ast_a, hir_a)) in ast_args.iter().zip(hir_args).enumerate() {
        let (expr, arg_hir) = match (ast_a, hir_a) {
            (CallArg::Value { expr, .. }, HirCallArg::ByReference(pl)) => {
                (expr, HirExpr::Place(pl.clone()))
            }
            (CallArg::Value { expr, .. }, HirCallArg::ByContent(e) | HirCallArg::ByValue(e)) => {
                (expr, e.clone())
            }
            _ => continue,
        };
        if idx < sig.param_strong_types.len() {
            let formal_strong = sig.param_strong_types.get(idx).and_then(Option::as_deref);
            let actual_strong = crate::typecheck::resolve_hir_expr_strong_type(
                &arg_hir,
                &ctx.layout.items,
                ctx.udf_sigs,
                ctx.interner,
            );
            crate::typecheck::validate_strong_typedef_pair(
                actual_strong.as_deref(),
                formal_strong,
                "INVOKE",
                expr.span(),
                ctx.sink,
            );
        }
        if let Some(Some((p_csym, p_mods))) = sig.param_oo_refs.get(idx)
            && let Some(src_oo) = crate::oo_iso2002::infer_hir_expr_oo_ref_type(&arg_hir, ctx)
        {
            let dst_oo = crate::oo_iso2002::OoRefStaticType {
                class_ext: p_csym.and_then(|cs| crate::oo_iso2002::resolve_class_sym_ext(cs, ctx)),
                modifiers: *p_mods,
                is_null: false,
            };
            crate::oo_iso2002::validate_oo_ref_compatibility(
                &dst_oo,
                &src_oo,
                "INVOKE USING",
                expr.span(),
                ctx,
            );
        }
    }

    if let (Some(ret_dref), Some(ret_pl)) = ret_pair {
        let actual_ret_strong = crate::typecheck::resolve_item_strong_type(
            ret_pl.item,
            &ctx.layout.items,
            ctx.interner,
        );
        crate::typecheck::validate_strong_typedef_pair(
            sig.return_strong_type.as_deref(),
            actual_ret_strong.as_deref(),
            "INVOKE RETURNING",
            ret_dref.span,
            ctx.sink,
        );
        if let Some(dst_oo) = crate::oo_iso2002::resolve_item_oo_ref_type(ret_pl.item, ctx)
            && let HirType::ObjectRef { class_sym } = sig.return_ty
        {
            let ret_cls = if m_canon == "NEW" || m_canon == "FACTORY-OBJECT" {
                Some(cls_ext.to_ascii_uppercase())
            } else {
                class_sym.and_then(|cs| crate::oo_iso2002::resolve_class_sym_ext(cs, ctx))
            };
            let src_oo = crate::oo_iso2002::OoRefStaticType {
                class_ext: ret_cls,
                modifiers: sig.return_oo_modifiers,
                is_null: false,
            };
            crate::oo_iso2002::validate_oo_ref_compatibility(
                &dst_oo,
                &src_oo,
                "INVOKE RETURNING",
                ret_dref.span,
                ctx,
            );
        }
    }
    let _ignored = core::hint::black_box(&(span));
}

/// Lowers `CallArg` slice into `Vec<HirCallArg>`.
///
/// # Arguments
///
/// * `args` - AST [`CallArg`] slice.
/// * `ctx` - Unit lowering context.
fn lower_oo_call_args(args: &[CallArg], ctx: &mut UnitLowerCtx<'_>) -> Vec<HirCallArg> {
    args.iter()
        .map(|arg| match arg {
            CallArg::Omitted(_) => HirCallArg::Omitted,
            CallArg::Value { mode, expr, .. } => {
                let (e_hir, _) = lower_expr_with_cat(expr, ctx);
                match mode {
                    PassingMode::ByValue => HirCallArg::ByValue(e_hir),
                    PassingMode::ByContent => HirCallArg::ByContent(e_hir),
                    PassingMode::ByReference => match e_hir {
                        HirExpr::Place(pl) => HirCallArg::ByReference(pl),
                        other => HirCallArg::ByContent(other),
                    },
                }
            }
        })
        .collect()
}

/// Extracts canonical uppercase method name if `expr` is a string or identifier literal.
///
/// # Arguments
///
/// * `expr` - Method name expression.
/// * `interner` - Symbol interner.
fn extract_literal_method_canon(expr: &Expr, interner: &SymbolInterner) -> Option<String> {
    match expr {
        Expr::Literal {
            atom: coblang_syntax::ast::ValueAtom::String { bytes, .. },
            ..
        } => Some(String::from_utf8_lossy(bytes).to_ascii_uppercase()),
        Expr::Literal {
            atom: coblang_syntax::ast::ValueAtom::Identifier(s),
            ..
        } => Some(sym_canon(*s, interner)),
        _ => None,
    }
}

/// Borrowed AST parts of `Stmt::XmlGenerate`.
pub(crate) struct XmlGenParts<'a> {
    /// Destination XML buffer reference.
    pub destination: &'a DataRef,
    /// Source record reference.
    pub source: &'a DataRef,
    /// Optional `COUNT IN` reference.
    pub count_in: Option<&'a DataRef>,
    /// Optional `ENCODING` expression.
    pub encoding: Option<&'a Expr>,
    /// `XML-DECLARATION` presence.
    pub xml_declaration: XmlDeclPresence,
    /// `ATTRIBUTES` presence.
    pub attributes: XmlAttrPresence,
    /// Optional `NAMESPACE` URI expression.
    pub namespace: Option<&'a Expr>,
    /// Optional `NAMESPACE-PREFIX` expression.
    pub namespace_prefix: Option<&'a Expr>,
    /// `NAME OF` clauses.
    pub name_mappings: &'a [MarkupNameClause],
    /// `TYPE OF` clauses.
    pub type_mappings: &'a [XmlTypeClause],
    /// `SUPPRESS` clauses.
    pub suppress_clauses: &'a [MarkupSuppressClause],
    /// Exception handlers.
    pub handlers: &'a EventHandlers,
    /// Lookahead terminator span immediately following `XML GENERATE`.
    pub end_span: SourceSpan,
    /// Statement span.
    pub span: SourceSpan,
}

/// Lowers `Stmt::XmlGenerate` into [`HirStmt::M20`] (`HirM20Stmt::XmlGenerate`).
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlGenParts`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_xml_generate_stmt(
    parts: &XmlGenParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let dst_opt = resolve_place(parts.destination, ctx);
    let src_opt = if sym_canon(parts.source.name.base, ctx.interner) == "ZZ-INVALID-MARKUP-SRC" {
        None
    } else {
        crate::lower_hir::resolve_place_allow_table(parts.source, ctx)
    };
    let src_root = src_opt.as_ref().map(|p| p.item);
    let cnt_opt = parts.count_in.and_then(|c| resolve_place(c, ctx));
    if let Some(enc) = parts.encoding {
        let _ignored = lower_expr_with_cat(enc, ctx);
    }
    let ns_hir = parts.namespace.map(|e| lower_expr_with_cat(e, ctx).0);
    let pfx_hir = parts
        .namespace_prefix
        .map(|e| lower_expr_with_cat(e, ctx).0);
    let name_overrides = lower_name_mappings(parts.name_mappings, src_root, ctx);
    let type_overrides = lower_xml_type_mappings(parts.type_mappings, src_root, ctx);
    let (field_suppress, generic_suppress) =
        lower_suppress_clauses(parts.suppress_clauses, src_root, ctx);
    let (on_exception, not_on_exception) = lower_event_handlers(parts.handlers, ctx);

    validate_xml_generate_semantics(
        parts,
        dst_opt.as_ref(),
        src_opt.as_ref(),
        cnt_opt.as_ref(),
        &type_overrides,
        ctx,
    );

    let (Some(destination), Some(source)) = (dst_opt, src_opt) else {
        return;
    };
    let dpc_comma = active_dpc_mode(parts.span, true, ctx);
    out.push(HirStmt::M20(Box::new(HirM20Stmt::XmlGenerate(Box::new(
        HirXmlGenerateStmt {
            destination,
            source,
            count_in: cnt_opt,
            xml_decl: match parts.xml_declaration {
                XmlDeclPresence::Omit => HirXmlDeclMode::Omit,
                XmlDeclPresence::Include => HirXmlDeclMode::Include,
            },
            attr_mode: match parts.attributes {
                XmlAttrPresence::ElementsOnly => HirXmlAttrMode::ElementsOnly,
                XmlAttrPresence::WithAttributes => HirXmlAttrMode::WithAttributes,
            },
            dpc_comma,
            namespace: ns_hir,
            namespace_prefix: pfx_hir,
            name_overrides,
            type_overrides,
            field_suppress,
            generic_suppress,
            on_exception,
            not_on_exception,
            span: parts.span,
        },
    )))));
}

/// Borrowed AST parts of `Stmt::XmlParse`.
pub(crate) struct XmlParseParts<'a> {
    /// Input XML expression.
    pub source: &'a Expr,
    /// Optional `ENCODING` expression.
    pub encoding: Option<&'a Expr>,
    /// Optional `VALIDATING` expression.
    pub validating: Option<&'a Expr>,
    /// Target mode (`BufferOrMnemonic` vs `ExplicitFile`) of `VALIDATING`.
    pub validating_kind: coblang_syntax::ast::XmlValidatingTargetKind,
    /// `PROCESSING PROCEDURE (start, thru)`.
    pub processing_proc: &'a (QualifiedName, Option<QualifiedName>),
    /// Exception handlers.
    pub handlers: &'a EventHandlers,
    /// Statement span.
    pub span: SourceSpan,
}

/// Lowers `Stmt::XmlParse` into [`HirStmt::M20`] (`HirM20Stmt::XmlParse`).
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlParseParts`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_xml_parse_stmt(
    parts: &XmlParseParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (src_hir, _) = lower_expr_with_cat(parts.source, ctx);
    let encoding_ccsid = parts
        .encoding
        .map(|enc| Box::new(lower_expr_with_cat(enc, ctx).0));
    let validating_schema = parts.validating.map(|val| {
        if let Expr::Data(dref) = val
            && dref.modifier == DataRefModifier::Plain
            && dref.name.qualifiers.is_empty()
            && dref.subscripts.is_empty()
            && dref.refmod.is_none()
        {
            if let Some(decl) = ctx
                .xml_schemas
                .iter()
                .find(|d| d.mnemonic == dref.name.base)
            {
                return HirXmlValidationSource::ExternalFile(decl.target);
            }
            if ctx
                .symtab
                .resolve_symbol_silent(ctx.scope, dref.name.base, &[])
                .is_none()
            {
                return HirXmlValidationSource::ExternalFile(dref.name.base);
            }
        }
        let lowered_val = Box::new(lower_expr_with_cat(val, ctx).0);
        match parts.validating_kind {
            coblang_syntax::ast::XmlValidatingTargetKind::ExplicitFile => {
                HirXmlValidationSource::ExternalFilePath(lowered_val)
            }
            coblang_syntax::ast::XmlValidatingTargetKind::BufferOrMnemonic => {
                HirXmlValidationSource::InMemoryBuffer(lowered_val)
            }
        }
    });
    let bounds = resolve_perform_proc_bounds(
        &parts.processing_proc.0,
        parts.processing_proc.1.as_ref(),
        ctx,
    );
    let (on_exception, not_on_exception) = lower_event_handlers(parts.handlers, ctx);
    let Some((proc_start, proc_end)) = bounds else {
        return;
    };
    let stream_mode = match ctx.dialect.xml_parse_mode {
        XmlParseMode::Xmlss => HirXmlStreamMode::Xmlss,
        XmlParseMode::Compat => HirXmlStreamMode::Compat,
    };
    out.push(HirStmt::M20(Box::new(HirM20Stmt::XmlParse(Box::new(
        HirXmlParseStmt {
            source: src_hir,
            encoding_ccsid,
            validating_schema,
            stream_mode,
            proc_start,
            proc_end,
            on_exception,
            not_on_exception,
            span: parts.span,
        },
    )))));
}

/// Borrowed AST parts of `Stmt::JsonGenerate`.
pub(crate) struct JsonGenParts<'a> {
    /// Destination JSON buffer reference.
    pub destination: &'a DataRef,
    /// Source COBOL item reference.
    pub source: &'a DataRef,
    /// Optional `COUNT IN` reference.
    pub count_in: Option<&'a DataRef>,
    /// `NAME OF` clauses.
    pub name_mappings: &'a [MarkupNameClause],
    /// `SUPPRESS` clauses.
    pub suppress_clauses: &'a [MarkupSuppressClause],
    /// `CONVERTING` boolean clauses.
    pub converting_clauses: &'a [JsonBoolClause],
    /// Exception handlers.
    pub handlers: &'a EventHandlers,
    /// Statement span.
    pub span: SourceSpan,
}

/// Lowers `Stmt::JsonGenerate` into [`HirStmt::M20`] (`HirM20Stmt::JsonGenerate`).
///
/// # Arguments
///
/// * `parts` - Borrowed [`JsonGenParts`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_json_generate_stmt(
    parts: &JsonGenParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let dst_opt = resolve_place(parts.destination, ctx);
    let src_opt = resolve_place(parts.source, ctx);
    let src_root = src_opt.as_ref().map(|p| p.item);
    let cnt_opt = parts.count_in.and_then(|c| resolve_place(c, ctx));
    let name_overrides = lower_name_mappings(parts.name_mappings, src_root, ctx);
    let (field_suppress, generic_suppress) =
        lower_suppress_clauses(parts.suppress_clauses, src_root, ctx);
    let bool_fields = lower_json_gen_bools(parts.converting_clauses, src_root, ctx);
    let (on_exception, not_on_exception) = lower_event_handlers(parts.handlers, ctx);

    let (Some(destination), Some(source)) = (dst_opt, src_opt) else {
        return;
    };
    let dpc_comma = active_dpc_mode(parts.span, false, ctx);
    out.push(HirStmt::M20(Box::new(HirM20Stmt::JsonGenerate(Box::new(
        HirJsonGenerateStmt {
            destination,
            source,
            count_in: cnt_opt,
            dpc_comma,
            name_overrides,
            field_suppress,
            generic_suppress,
            bool_fields,
            on_exception,
            not_on_exception,
            span: parts.span,
        },
    )))));
}

/// Borrowed AST parts of `Stmt::JsonParse`.
pub(crate) struct JsonParseParts<'a> {
    /// Input JSON text expression.
    pub source: &'a Expr,
    /// Target COBOL record reference.
    pub destination: &'a DataRef,
    /// `WITH DETAIL` presence.
    pub detail: JsonDetailPresence,
    /// `NAME OF` clauses.
    pub name_mappings: &'a [MarkupNameClause],
    /// `SUPPRESS` clauses.
    pub suppress_clauses: &'a [MarkupSuppressClause],
    /// `CONVERTING` boolean clauses.
    pub converting_clauses: &'a [JsonBoolClause],
    /// Exception handlers.
    pub handlers: &'a EventHandlers,
    /// Statement span.
    pub span: SourceSpan,
}

/// Lowers `Stmt::JsonParse` into [`HirStmt::M20`] (`HirM20Stmt::JsonParse`).
///
/// # Arguments
///
/// * `parts` - Borrowed [`JsonParseParts`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_json_parse_stmt(
    parts: &JsonParseParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (src_hir, _) = lower_expr_with_cat(parts.source, ctx);
    let dst_opt = resolve_place(parts.destination, ctx);
    let dst_root = dst_opt.as_ref().map(|p| p.item);
    let name_overrides = lower_name_mappings(parts.name_mappings, dst_root, ctx);
    let (field_suppress, _) = lower_suppress_clauses(parts.suppress_clauses, dst_root, ctx);
    let suppressed_fields = field_suppress.into_iter().map(|(id, _)| id).collect();
    let bool_fields = lower_json_parse_bools(parts.converting_clauses, dst_root, ctx);
    let (on_exception, not_on_exception) = lower_event_handlers(parts.handlers, ctx);

    let Some(destination) = dst_opt else {
        return;
    };
    out.push(HirStmt::M20(Box::new(HirM20Stmt::JsonParse(Box::new(
        HirJsonParseStmt {
            source: src_hir,
            destination,
            detail: match parts.detail {
                JsonDetailPresence::Standard => HirJsonDetailMode::Standard,
                JsonDetailPresence::WithDetail => HirJsonDetailMode::WithDetail,
            },
            name_overrides,
            suppressed_fields,
            bool_fields,
            on_exception,
            not_on_exception,
            span: parts.span,
        },
    )))));
}

/// Resolves a subclause `DataRef`, implicitly qualifying unqualified names under `root_item` if needed.
///
/// # Arguments
///
/// * `dref` - Subclause target [`DataRef`].
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
fn resolve_markup_place(
    dref: &DataRef,
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<coblang_hir::HirPlace> {
    if sym_canon(dref.name.base, ctx.interner) == "ZZ-INVALID-MARKUP-SRC" {
        return None;
    }
    let root_qual = root_item
        .filter(|_| dref.name.qualifiers.is_empty())
        .and_then(|rid| ctx.layout.items.get(rid.as_u32() as usize))
        .and_then(|i| i.name)
        .filter(|&rsym| {
            ctx.symtab
                .resolve_symbol_silent(ctx.scope, dref.name.base, &[rsym])
                .is_some()
        });
    if let Some(root_sym) = root_qual {
        let mut qref = dref.clone();
        qref.name.qualifiers.push(root_sym);
        return crate::lower_hir::resolve_place_allow_table(&qref, ctx);
    }
    crate::lower_hir::resolve_place_allow_table(dref, ctx)
}

/// Resolves `NAME OF` clauses into `(DataItemId, HirMarkupNameOverride)`.
///
/// # Arguments
///
/// * `clauses` - Parsed [`MarkupNameClause`] list.
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
fn lower_name_mappings(
    clauses: &[MarkupNameClause],
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(DataItemId, HirMarkupNameOverride)> {
    let mut out = Vec::with_capacity(clauses.len());
    for c in clauses {
        if let Some(pl) = resolve_markup_place(&c.target, root_item, ctx) {
            let ov = match c.override_name {
                MarkupNameTarget::Omitted => HirMarkupNameOverride::Omitted,
                MarkupNameTarget::Literal(sym) => {
                    HirMarkupNameOverride::Rename(sym_orig(sym, ctx.interner))
                }
            };
            out.push((pl.item, ov));
        }
    }
    out
}

/// Resolves `TYPE OF` clauses into `(DataItemId, HirXmlNodeType)`.
///
/// # Arguments
///
/// * `clauses` - Parsed [`XmlTypeClause`] list.
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
fn lower_xml_type_mappings(
    clauses: &[XmlTypeClause],
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(DataItemId, HirXmlNodeType)> {
    let mut out = Vec::with_capacity(clauses.len());
    for c in clauses {
        if let Some(pl) = resolve_markup_place(&c.target, root_item, ctx) {
            let nt = match c.node_type {
                XmlNodeTypeClause::Attribute => HirXmlNodeType::Attribute,
                XmlNodeTypeClause::Element => HirXmlNodeType::Element,
                XmlNodeTypeClause::Content => HirXmlNodeType::Content,
            };
            out.push((pl.item, nt));
        }
    }
    out
}

/// Resolves `SUPPRESS` clauses into field-targeted and generic rules.
///
/// # Arguments
///
/// * `clauses` - Parsed [`MarkupSuppressClause`] list.
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
fn lower_suppress_clauses(
    clauses: &[MarkupSuppressClause],
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> (Vec<(DataItemId, u8)>, Vec<HirGenericSuppressRule>) {
    let mut field_out = Vec::new();
    let mut gen_out = Vec::new();
    for c in clauses {
        let mask = encode_suppress_conds(&c.conditions);
        match &c.subject {
            MarkupSuppressSubject::Field(dref) => {
                if let Some(pl) = resolve_markup_place(dref, root_item, ctx) {
                    field_out.push((pl.item, mask));
                }
            }
            MarkupSuppressSubject::Generic {
                category,
                node_kind,
            } => {
                let category_code = match category {
                    MarkupSuppressGenericKind::Any => 0,
                    MarkupSuppressGenericKind::Numeric => 1,
                    MarkupSuppressGenericKind::Nonnumeric => 2,
                };
                let placement_code = match node_kind {
                    MarkupSuppressNodeKind::Any => 0,
                    MarkupSuppressNodeKind::Element => 1,
                    MarkupSuppressNodeKind::Attribute => 2,
                    MarkupSuppressNodeKind::Content => 3,
                };
                gen_out.push(HirGenericSuppressRule {
                    category_code,
                    placement_code,
                    cond_mask: mask,
                });
            }
        }
    }
    (field_out, gen_out)
}

/// Encodes `MarkupSuppressCond` atoms into a bitmask (`0` = unconditional).
///
/// # Arguments
///
/// * `conds` - Figurative condition atoms (`ZERO`, `SPACE`, `LOW-VALUE`, `HIGH-VALUE`).
fn encode_suppress_conds(conds: &[MarkupSuppressCond]) -> u8 {
    let mut bits = 0_u8;
    for c in conds {
        match c {
            MarkupSuppressCond::Zero => bits |= 1,
            MarkupSuppressCond::Space => bits |= 2,
            MarkupSuppressCond::LowValue => bits |= 4,
            MarkupSuppressCond::HighValue => bits |= 8,
        }
    }
    bits
}

/// Resolves `CONVERTING ... TO BOOLEAN` clauses for `JSON GENERATE`.
///
/// # Arguments
///
/// * `clauses` - Parsed [`JsonBoolClause`] list.
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
fn lower_json_gen_bools(
    clauses: &[JsonBoolClause],
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(DataItemId, String)> {
    let mut out = Vec::new();
    for c in clauses {
        if let Some(pl) = resolve_markup_place(&c.target, root_item, ctx) {
            let lit = resolve_bool_truth_lit(c.cond_sym, ctx).0;
            out.push((pl.item, lit));
        }
    }
    out
}

/// Resolves `CONVERTING ... FROM BOOLEAN` clauses for `JSON PARSE`.
///
/// # Arguments
///
/// * `clauses` - Parsed [`JsonBoolClause`] list.
/// * `root_item` - Optional enclosing record [`DataItemId`].
/// * `ctx` - Unit lowering context.
fn lower_json_parse_bools(
    clauses: &[JsonBoolClause],
    root_item: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Vec<(DataItemId, String, String)> {
    let mut out = Vec::new();
    for c in clauses {
        if let Some(pl) = resolve_markup_place(&c.target, root_item, ctx) {
            let (t_lit, def_f_lit) = resolve_bool_truth_lit(c.cond_sym, ctx);
            let f_lit = c
                .false_sym
                .map_or(def_f_lit, |fs| sym_orig(fs, ctx.interner));
            out.push((pl.item, t_lit, f_lit));
        }
    }
    out
}

/// Resolves `(true_literal, false_literal)` from an optional level-`88` condition or literal symbol.
///
/// # Arguments
///
/// * `cond_sym` - Optional level-`88` condition name or truth literal [`SymbolId`].
/// * `ctx` - Unit lowering context.
fn resolve_bool_truth_lit(cond_sym: Option<SymbolId>, ctx: &UnitLowerCtx<'_>) -> (String, String) {
    if let Some(sym) = cond_sym {
        let resolved_c88 = ctx
            .symtab
            .resolve_symbol_silent(ctx.scope, sym, &[])
            .and_then(|rs| match rs {
                ResolvedSymbol::Condition88(idx) => ctx.layout.conditions_88.get(idx),
                _ => None,
            });
        if let Some(c88) = resolved_c88 {
            let t = c88
                .ranges
                .first()
                .map_or_else(String::new, |(lo, _)| const_to_text(lo, ctx.interner));
            let f = c88
                .false_value
                .as_ref()
                .map_or_else(|| String::from("0"), |fv| const_to_text(fv, ctx.interner));
            return (t, f);
        }
        return (sym_orig(sym, ctx.interner), String::from("0"));
    }
    (String::from("1"), String::from("0"))
}

/// Renders a [`coblang_hir::HirConstValue`] into a plain string for boolean truth matching.
///
/// # Arguments
///
/// * `val` - HIR constant value.
/// * `interner` - Symbol interner.
fn const_to_text(val: &coblang_hir::HirConstValue, interner: &SymbolInterner) -> String {
    match val {
        coblang_hir::HirConstValue::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        coblang_hir::HirConstValue::Decimal { text, .. } => sym_orig(*text, interner),
        coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Zero) => {
            String::from("0")
        }
        coblang_hir::HirConstValue::Figurative(coblang_hir::HirFigurative::Space) => {
            String::from(" ")
        }
        _ => String::from("1"),
    }
}

/// Computes the effective [`HirDecimalCommaMode`] at `stmt_span` (`$SET DPC-IN-DATA` overrides `dialect.dpc_in_data`).
///
/// # Arguments
///
/// * `stmt_span` - Statement source span.
/// * `for_xml` - `true` for `XML GENERATE`, `false` for `JSON GENERATE`.
/// * `ctx` - Unit lowering context.
fn active_dpc_mode(
    stmt_span: SourceSpan,
    for_xml: bool,
    ctx: &UnitLowerCtx<'_>,
) -> HirDecimalCommaMode {
    if ctx.decimal_point != DecimalPointKind::Comma {
        return HirDecimalCommaMode::Period;
    }
    let mut mode: DpcInDataMode = ctx.dialect.dpc_in_data;
    for rec in ctx.dpc_directives {
        if rec.span.file_id == stmt_span.file_id && rec.span.start <= stmt_span.start {
            mode = rec.mode;
        }
    }
    let applies = if for_xml {
        mode.applies_to_xml()
    } else {
        mode.applies_to_json()
    };
    if applies {
        HirDecimalCommaMode::Comma
    } else {
        HirDecimalCommaMode::Period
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

/// Validates ISO/GnuCOBOL semantic constraints on `XML GENERATE`.
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlGenParts`].
/// * `dst_opt` - Resolved receiving buffer place, if any.
/// * `src_opt` - Resolved input record place, if any.
/// * `cnt_opt` - Resolved `COUNT IN` place, if any.
/// * `type_overrides` - Resolved `(DataItemId, HirXmlNodeType)` list.
/// * `ctx` - Unit lowering context.
fn validate_xml_generate_semantics(
    parts: &XmlGenParts<'_>,
    dst_opt: Option<&coblang_hir::HirPlace>,
    src_opt: Option<&coblang_hir::HirPlace>,
    cnt_opt: Option<&coblang_hir::HirPlace>,
    type_overrides: &[(DataItemId, HirXmlNodeType)],
    ctx: &mut UnitLowerCtx<'_>,
) {
    dst_opt
        .and_then(|p| ctx.layout.items.get(p.item.as_u32() as usize))
        .into_iter()
        .for_each(|dst_item| {
            if !matches!(
                dst_item.ty,
                HirType::Alphanumeric { .. }
                    | HirType::National { .. }
                    | HirType::Utf8 { .. }
                    | HirType::Utf8Chars { .. }
                    | HirType::Group { .. }
            ) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(parts.destination.span),
                    String::from("`XML GENERATE` receiving item must be alphanumeric or national"),
                ));
            }
            if matches!(
                dst_item.ty,
                HirType::Alphanumeric {
                    justified: JustifiedSpec::Right,
                    ..
                } | HirType::National {
                    justified: JustifiedSpec::Right,
                    ..
                }
            ) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(parts.destination.span),
                    String::from("`XML GENERATE` receiving item may not be `JUSTIFIED RIGHT`"),
                ));
            }
            if !parts.destination.subscripts.is_empty() {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(parts.destination.span),
                    String::from("`XML GENERATE` receiving item may not be subscripted"),
                ));
            }
            if parts.destination.refmod.is_some() {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(parts.destination.span),
                    String::from("`XML GENERATE` receiving item may not be reference modified"),
                ));
            }
        });

    if let Some(cnt_ref) = parts.count_in {
        cnt_opt
            .and_then(|p| ctx.layout.items.get(p.item.as_u32() as usize))
            .into_iter()
            .for_each(|cnt_item| match cnt_item.ty {
                HirType::ZonedDecimal { scale, .. }
                | HirType::PackedDecimal { scale, .. }
                | HirType::BinaryInt { scale, .. } => {
                    if scale.get() < 0 {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0008TypeMismatch,
                            Some(cnt_ref.span),
                            String::from("`COUNT IN` item may not have `P` scaling in `PICTURE`"),
                        ));
                    } else if scale.get() > 0 {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0008TypeMismatch,
                            Some(cnt_ref.span),
                            String::from("`COUNT IN` item must be an integer"),
                        ));
                    }
                }
                _ => {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(cnt_ref.span),
                        String::from("`COUNT IN` item must be an integer"),
                    ));
                }
            });
    }

    validate_xml_namespace_clauses(parts, ctx);
    let src_root = src_opt.map(|p| p.item);
    if let Some((src_id, src_item)) = src_opt.and_then(|p| {
        ctx.layout
            .items
            .get(p.item.as_u32() as usize)
            .map(|it| (p.item, it.clone()))
    }) {
        validate_xml_source_record(parts, src_id, &src_item, type_overrides, ctx);
    }
    validate_xml_subclauses(parts, src_root, ctx);
}

/// Returns `true` when `item` is ignored by `XML GENERATE` (unnamed `FILLER`, `REDEFINES`, `66`, `Pointer`, `Bit`, `ObjectRef`).
///
/// # Arguments
///
/// * `item` - Candidate [`HirDataItem`].
fn is_xml_ignored_item(item: &HirDataItem) -> bool {
    item.name.is_none()
        || item.redefines.is_some()
        || item.level == LevelNumber::Renames66
        || matches!(
            item.ty,
            HirType::Pointer
                | HirType::ProgramPointer
                | HirType::Bit { .. }
                | HirType::ObjectRef { .. }
        )
}

/// Validates the `FROM` record tree, `WITH ATTRIBUTES`, and `OCCURS` warnings on `XML GENERATE`.
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlGenParts`].
/// * `src_id` - Resolved `FROM` [`DataItemId`].
/// * `src_item` - Resolved `FROM` [`HirDataItem`].
/// * `type_overrides` - Resolved `TYPE OF` pairs.
/// * `ctx` - Unit lowering context.
fn validate_xml_source_record(
    parts: &XmlGenParts<'_>,
    src_id: DataItemId,
    src_item: &HirDataItem,
    type_overrides: &[(DataItemId, HirXmlNodeType)],
    ctx: &mut UnitLowerCtx<'_>,
) {
    if parts.source.refmod.is_some() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.source.span),
            String::from("`XML GENERATE` input record may not be reference modified"),
        ));
    }
    if src_item.level == LevelNumber::Renames66 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.source.span),
            String::from("`XML GENERATE` input record may not have `RENAMES` clause"),
        ));
        return;
    }

    let base_dims = src_item.dimensions.len();
    let mut has_occurs = base_dims > 0;
    let mut non_ignored_count = 0_usize;
    let mut seen_names = BTreeSet::new();
    let mut has_dup_name = false;
    collect_xml_tree_stats(
        src_id,
        base_dims,
        &ctx.layout.items,
        &mut non_ignored_count,
        &mut has_occurs,
        &mut seen_names,
        &mut has_dup_name,
    );

    if matches!(src_item.ty, HirType::Group { .. }) && non_ignored_count == 0 {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.source.span),
            String::from("all children of `XML GENERATE` input record are ignored"),
        ));
    } else if has_dup_name {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(parts.source.span),
            String::from("`XML GENERATE` input record has subrecords with non-unique names"),
        ));
    }

    if has_occurs {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unfinished,
            Some(parts.end_span),
            String::from("`OCCURS` items in `XML GENERATE`"),
        ));
    }

    if parts.attributes == XmlAttrPresence::WithAttributes
        && matches!(src_item.ty, HirType::Group { .. })
    {
        let any_attr_child = src_item.children.iter().any(|&cid| {
            ctx.layout
                .items
                .get(cid.as_u32() as usize)
                .is_some_and(|ch| {
                    !is_xml_ignored_item(ch)
                        && !matches!(ch.ty, HirType::Group { .. })
                        && ch.dimensions.len() == base_dims
                        && !type_overrides
                            .iter()
                            .any(|&(tid, nt)| tid == cid && nt != HirXmlNodeType::Attribute)
                })
        });
        if !any_attr_child {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(parts.end_span),
                String::from("`WITH ATTRIBUTES` specified, but no attributes can be generated"),
            ));
        }
    }
}

/// Recursively inspects `parent_id`'s children for non-ignored count, `OCCURS`, and duplicate names.
///
/// # Arguments
///
/// * `parent_id` - Enclosing group [`DataItemId`].
/// * `parent_dims` - Outer `OCCURS` dimension depth at `parent_id`.
/// * `items` - Program [`HirDataItem`] slice.
/// * `non_ignored` - Counter of non-ignored descendants.
/// * `has_occurs` - Set to `true` when any non-ignored descendant adds an `OCCURS` dimension.
/// * `seen_names` - Visited canonical field symbols.
/// * `has_dup_name` - Set to `true` when a duplicate symbol is encountered.
fn collect_xml_tree_stats(
    parent_id: DataItemId,
    parent_dims: usize,
    items: &[HirDataItem],
    non_ignored: &mut usize,
    has_occurs: &mut bool,
    seen_names: &mut BTreeSet<SymbolId>,
    has_dup_name: &mut bool,
) {
    let Some(parent) = items.get(parent_id.as_u32() as usize) else {
        return;
    };
    for ch_id_and_item in parent
        .children
        .iter()
        .filter_map(|&cid| items.get(cid.as_u32() as usize).map(|ch| (cid, ch)))
    {
        let (cid, ch) = ch_id_and_item;
        let Some(sym) = ch.name else {
            continue;
        };
        if is_xml_ignored_item(ch) {
            continue;
        }
        *non_ignored += 1;
        if ch.dimensions.len() > parent_dims {
            *has_occurs = true;
        }
        if !seen_names.insert(sym) {
            *has_dup_name = true;
        }
        collect_xml_tree_stats(
            cid,
            ch.dimensions.len(),
            items,
            non_ignored,
            has_occurs,
            seen_names,
            has_dup_name,
        );
    }
}

/// Validates `NAMESPACE` and `NAMESPACE-PREFIX` expressions on `XML GENERATE`.
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlGenParts`].
/// * `ctx` - Unit lowering context.
fn validate_xml_namespace_clauses(parts: &XmlGenParts<'_>, ctx: &mut UnitLowerCtx<'_>) {
    for (expr_opt, is_prefix) in [(parts.namespace, false), (parts.namespace_prefix, true)] {
        let Some(expr) = expr_opt else {
            continue;
        };
        let label = if is_prefix {
            "NAMESPACE-PREFIX"
        } else {
            "NAMESPACE"
        };
        match expr {
            Expr::Literal { atom, span } => match atom {
                coblang_syntax::ast::ValueAtom::Figurative(_) => {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(parts.end_span),
                        format!("`{label}` may not be a figurative constant"),
                    ));
                }
                coblang_syntax::ast::ValueAtom::String { bytes, .. } => {
                    let valid = if is_prefix {
                        is_valid_xml_name_bytes(bytes, false)
                    } else {
                        is_valid_uri_bytes(bytes)
                    };
                    if !valid {
                        ctx.sink.emit(Diagnostic::error(
                            DiagnosticCode::E0008TypeMismatch,
                            Some(*span),
                            format!("`{label}` literal is not valid"),
                        ));
                    }
                }
                _ => {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(*span),
                        format!("`{label}` must be alphanumeric or national"),
                    ));
                }
            },
            Expr::Data(dref) => {
                let resolved_ty = ctx
                    .symtab
                    .resolve_symbol_silent(ctx.scope, dref.name.base, &dref.name.qualifiers)
                    .and_then(|sym| match sym {
                        ResolvedSymbol::DataItem(did) => {
                            ctx.layout.items.get(did.as_u32() as usize)
                        }
                        _ => None,
                    });
                if let Some(it) = resolved_ty
                    && !matches!(
                        it.ty,
                        HirType::Alphanumeric { .. }
                            | HirType::National { .. }
                            | HirType::Utf8 { .. }
                            | HirType::Utf8Chars { .. }
                            | HirType::Group { .. }
                    )
                {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(dref.span),
                        format!("`{label}` must be alphanumeric or national"),
                    ));
                }
            }
            _ => {}
        }
    }
}

/// Validates `NAME OF`, `TYPE OF`, and `SUPPRESS` clauses on `XML GENERATE`.
///
/// # Arguments
///
/// * `parts` - Borrowed [`XmlGenParts`].
/// * `src_root` - Optional `FROM` record [`DataItemId`].
/// * `ctx` - Unit lowering context.
fn validate_xml_subclauses(
    parts: &XmlGenParts<'_>,
    src_root: Option<DataItemId>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    for c in parts.name_mappings {
        check_no_refmod_or_sub(&c.target, "NAME OF", ctx.sink);
        if let MarkupNameTarget::Literal(sym) = c.override_name
            && !is_valid_xml_name_bytes(sym_orig(sym, ctx.interner).as_bytes(), true)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(c.span),
                String::from("`NAME OF` literal must be a valid XML name"),
            ));
        }
        if let Some((root, did, _, ignored)) =
            src_root.and_then(|r| lookup_markup_item_with_data(&c.target, r, ctx))
        {
            if did != root && !is_strict_descendant(did, root, &ctx.layout.items) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(c.target.span),
                    String::from("`NAME OF` item must be the input record or a child of it"),
                ));
            } else if did != root && ignored {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(c.target.span),
                    String::from("`NAME OF` item may not be an ignored item"),
                ));
            }
        }
    }

    for c in parts.type_mappings {
        check_no_refmod_or_sub(&c.target, "TYPE OF", ctx.sink);
        if let Some((root, did, item_ty, ignored)) =
            src_root.and_then(|r| lookup_markup_item_with_data(&c.target, r, ctx))
        {
            if matches!(item_ty, HirType::Group { .. }) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(c.target.span),
                    String::from("`TYPE OF` item must be elementary"),
                ));
            }
            if !is_strict_descendant(did, root, &ctx.layout.items) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(c.target.span),
                    String::from("`TYPE OF` item must be a child of the input record"),
                ));
            } else if ignored {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(c.target.span),
                    String::from("`TYPE OF` item may not be an ignored item"),
                ));
            }
        }
    }

    for c in parts.suppress_clauses {
        let MarkupSuppressSubject::Field(dref) = &c.subject else {
            continue;
        };
        if sym_canon(dref.name.base, ctx.interner) == "ZZ-INVALID-MARKUP-SRC" {
            continue;
        }
        check_no_refmod_or_sub(dref, "SUPPRESS", ctx.sink);
        let Some((root, did, item_ty, ignored)) =
            src_root.and_then(|r| lookup_markup_item_with_data(dref, r, ctx))
        else {
            continue;
        };
        if !c.conditions.is_empty() && matches!(item_ty, HirType::Group { .. }) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                String::from("`SUPPRESS ... WHEN` item must be elementary"),
            ));
        }
        if !is_strict_descendant(did, root, &ctx.layout.items) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                String::from("`SUPPRESS` item must be a child of the input record"),
            ));
        } else if ignored {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(dref.span),
                String::from("`SUPPRESS` item may not be an ignored item"),
            ));
        }
        validate_suppress_when_type(&item_ty, &c.conditions, dref.span, ctx.sink);
    }
}

/// Validates `SUPPRESS ... WHEN` condition compatibility with `ty`.
///
/// # Arguments
///
/// * `ty` - Target item [`HirType`].
/// * `conds` - `WHEN` figurative conditions.
/// * `span` - Diagnostic span.
/// * `sink` - Diagnostic sink.
fn validate_suppress_when_type(
    ty: &HirType,
    conds: &[MarkupSuppressCond],
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let is_display_or_nat = matches!(
        ty,
        HirType::Alphabetic { .. }
            | HirType::Alphanumeric { .. }
            | HirType::AlphanumericEdited { .. }
            | HirType::ZonedDecimal { .. }
            | HirType::NumericEdited { .. }
            | HirType::National { .. }
            | HirType::NationalEdited { .. }
            | HirType::Utf8 { .. }
            | HirType::Utf8Chars { .. }
            | HirType::Group { .. }
    );
    if conds.contains(&MarkupSuppressCond::Space) && !is_display_or_nat {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("`SUPPRESS WHEN SPACES` item must be `USAGE DISPLAY` or `NATIONAL`"),
        ));
    }
    if conds.contains(&MarkupSuppressCond::LowValue)
        || conds.contains(&MarkupSuppressCond::HighValue)
    {
        if !is_display_or_nat {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from(
                    "`SUPPRESS WHEN LOW/HIGH-VALUE` item must be `USAGE DISPLAY` or `NATIONAL`",
                ),
            ));
        }
        let non_integer_scale = match ty {
            HirType::ZonedDecimal { scale, .. }
            | HirType::PackedDecimal { scale, .. }
            | HirType::BinaryInt { scale, .. } => scale.get() != 0,
            HirType::FloatBinary { .. } | HirType::FloatDecimal { .. } => true,
            _ => false,
        };
        if non_integer_scale {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                String::from("`SUPPRESS WHEN LOW/HIGH-VALUE` numeric item must be an integer"),
            ));
        }
    }
}

/// Emits errors when `dref` carries subscripts or reference modification.
///
/// # Arguments
///
/// * `dref` - Subclause [`DataRef`].
/// * `clause` - Clause label (`NAME OF`, `TYPE OF`, `SUPPRESS`).
/// * `sink` - Diagnostic sink.
fn check_no_refmod_or_sub(dref: &DataRef, clause: &str, sink: &mut DiagnosticSink) {
    if !dref.subscripts.is_empty() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            format!("`{clause}` item may not be subscripted"),
        ));
    }
    if dref.refmod.is_some() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            format!("`{clause}` item may not be reference modified"),
        ));
    }
}

/// Silently resolves `dref` (qualifying under `root` when unqualified) to `(root, did, ty, is_ignored)`.
///
/// # Arguments
///
/// * `dref` - Subclause [`DataRef`].
/// * `root` - Enclosing input record [`DataItemId`].
/// * `ctx` - Unit lowering context.
fn lookup_markup_item_with_data(
    dref: &DataRef,
    root: DataItemId,
    ctx: &UnitLowerCtx<'_>,
) -> Option<(DataItemId, DataItemId, HirType, bool)> {
    let by_root = dref
        .name
        .qualifiers
        .is_empty()
        .then(|| ctx.layout.items.get(root.as_u32() as usize))
        .flatten()
        .and_then(|i| i.name)
        .and_then(|root_sym| {
            ctx.symtab
                .resolve_symbol_silent(ctx.scope, dref.name.base, &[root_sym])
        });
    let sym = by_root.or_else(|| {
        ctx.symtab
            .resolve_symbol_silent(ctx.scope, dref.name.base, &dref.name.qualifiers)
    })?;
    let ResolvedSymbol::DataItem(did) = sym else {
        return None;
    };
    ctx.layout
        .items
        .get(did.as_u32() as usize)
        .map(|it| (root, did, it.ty.clone(), is_xml_ignored_item(it)))
}

/// Returns `true` when `child` is a strict descendant of `ancestor` in `items`.
///
/// # Arguments
///
/// * `child` - Candidate descendant [`DataItemId`].
/// * `ancestor` - Candidate ancestor [`DataItemId`].
/// * `items` - Program [`HirDataItem`] slice.
fn is_strict_descendant(child: DataItemId, ancestor: DataItemId, items: &[HirDataItem]) -> bool {
    let mut cur = items.get(child.as_u32() as usize).and_then(|i| i.parent);
    while let Some(pid) = cur {
        if pid == ancestor {
            return true;
        }
        cur = items.get(pid.as_u32() as usize).and_then(|i| i.parent);
    }
    false
}

/// Returns `true` when `bytes` forms a valid URI literal for `NAMESPACE`.
///
/// # Arguments
///
/// * `bytes` - Raw literal bytes.
fn is_valid_uri_bytes(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|&b| b > 0x20 && !matches!(b, b'<' | b'>' | b'"'))
}

/// Returns `true` when `bytes` forms a valid XML Name (`allow_colon = true`) or `NCName` (`false`).
///
/// # Arguments
///
/// * `bytes` - Raw literal bytes.
/// * `allow_colon` - Whether `':'` is permitted.
fn is_valid_xml_name_bytes(bytes: &[u8], allow_colon: bool) -> bool {
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    let start_ok = first.is_ascii_alphabetic()
        || first == b'_'
        || (allow_colon && first == b':')
        || first >= 0x80;
    start_ok
        && rest.iter().all(|&b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'_' | b'-' | b'.')
                || (allow_colon && b == b':')
                || b >= 0x80
        })
}

/// Unit tests for Milestone 20 `XML`, `JSON`, and Object-Oriented COBOL semantic validation & HIR lowering.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use coblang_common::{DataItemId, Dialect, ScaleFactor, SourceFormat};
    use coblang_diag::{
        DiagnosticSink, DialectConfig, DpcInDataMode, FeatureDisposition, SourceMap,
        SymbolInterner, WarningPolicy,
    };
    use coblang_hir::{HirConstValue, HirDecimalSign, HirFigurative, ResolvedHirModule};
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_syntax::parse_preprocessed_unit;

    use super::*;

    /// Asserts `cond` without introducing an untaken branch in `mod tests`.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Compiles `src` under `dcfg`, returning diagnostic messages and optional lowered [`ResolvedHirModule`].
    ///
    /// # Arguments
    ///
    /// * `src` - Free-format COBOL source text.
    /// * `dcfg` - Active [`DialectConfig`].
    fn compile_with_cfg(
        src: &str,
        dcfg: &DialectConfig,
    ) -> (Vec<String>, Option<ResolvedHirModule>) {
        let mut resolver = InMemoryCopybookResolver::new();
        resolver.insert(
            None,
            "MKPCPY",
            "MKPCPY.cpy",
            "      >>SET DPC-IN-DATA \"NONE\"\n",
        );
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 500);
        let hir_opt = preprocess_source_file(
            "m20t.cob",
            Path::new("m20t.cob"),
            src,
            &pp_cfg,
            &mut sm,
            &mut sink,
        )
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink).ok())
        .and_then(|grp| crate::lower_compilation_group(&grp, dcfg, &mut interner, &mut sink).ok());
        let msgs = sink
            .diagnostics()
            .iter()
            .map(|d| d.message.clone())
            .collect();
        (msgs, hir_opt)
    }

    /// COBOL fixture for unconformable `Dialect::Gnu` OO `INTERFACE-ID` and `CLASS-ID` rejection.
    const GNU_CLS_SRC: &str = r"
IDENTIFICATION DIVISION.
INTERFACE-ID. GIFACE.
END INTERFACE GIFACE.

IDENTIFICATION DIVISION.
CLASS-ID. GCLS.
ENVIRONMENT DIVISION.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. F1.
PROCEDURE DIVISION.
    GOBACK.
END METHOD F1.
END FACTORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X.
PROCEDURE DIVISION.
METHOD-ID. M1.
PROCEDURE DIVISION.
    GOBACK.
END METHOD M1.
END OBJECT.
END CLASS GCLS.
";

    /// COBOL fixture for valid Phase-1 + Phase-2 OO lowering (`INTERFACE`, `FACTORY`, `OBJECT`, `SUPER`, `::`).
    const OO_VALID_SRC: &str = r#"
IDENTIFICATION DIVISION.
INTERFACE-ID. IBASE.
END INTERFACE IBASE.

IDENTIFICATION DIVISION.
INTERFACE-ID. IPARENT INHERITS IBASE.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    INTERFACE IBASE.
PROCEDURE DIVISION.
METHOD-ID. IMETH.
DATA DIVISION.
LINKAGE SECTION.
01 IA PIC X(4).
01 IR PIC 9(4) COMP-5.
PROCEDURE DIVISION USING IA RETURNING IR.
END METHOD IMETH.
END INTERFACE IPARENT.

IDENTIFICATION DIVISION.
CLASS-ID. PBASE.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
77 P-SCALAR PIC 9(4) COMP-5 VALUE 1.
01 P-GRP.
   05 P-SUB PIC X(4) VALUE "BASE".
   88 P-IS-BASE VALUE "BASE".
PROCEDURE DIVISION.
METHOD-ID. BASEM.
DATA DIVISION.
LINKAGE SECTION.
01 A1 PIC X(4).
01 A2 PIC X(4).
01 RGRP.
   05 R1 PIC X(4).
PROCEDURE DIVISION USING BY VALUE A1 OPTIONAL A2 RETURNING RGRP.
    GOBACK.
END METHOD BASEM.
END OBJECT.
END CLASS PBASE.

IDENTIFICATION DIVISION.
CLASS-ID. PSECOND INHERITS PBASE.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS PBASE.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. SINGLE-SUP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(4) VALUE "ABCD".
01 R PIC X(4).
PROCEDURE DIVISION.
    IF SELF = SELF
        CONTINUE
    END-IF
    INVOKE SUPER "BASEM" USING BY CONTENT X OMITTED RETURNING R
    GOBACK.
END METHOD SINGLE-SUP.
END OBJECT.
END CLASS PSECOND.

IDENTIFICATION DIVISION.
CLASS-ID. CHILDCLS INHERITS PBASE, PSECOND.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS PBASE
    CLASS PSECOND
    INTERFACE IPARENT.
FACTORY.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 FAC-G.
   05 FAC-SUB PIC X(2).
77 FAC-CNT PIC 9(4) COMP-5.
01 FILLER PIC X.
PROCEDURE DIVISION.
METHOD-ID. GET PROPERTY PVAL.
DATA DIVISION.
LINKAGE SECTION.
01 R-USAGE USAGE BINARY-LONG.
PROCEDURE DIVISION RETURNING R-USAGE.
    GOBACK.
END METHOD.
METHOD-ID. MAKEOBJ.
DATA DIVISION.
LINKAGE SECTION.
01 R-OBJ USAGE OBJECT REFERENCE PBASE.
PROCEDURE DIVISION RETURNING R-OBJ.
    GOBACK.
END METHOD MAKEOBJ.
END FACTORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 C-OBJ-REF USAGE OBJECT REFERENCE PBASE.
01 C-ACT-REF USAGE OBJECT REFERENCE ACTIVE-CLASS.
01 C-ITEM PIC X(4).
PROCEDURE DIVISION.
METHOD-ID. OBJM.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    INTERFACE IPARENT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(4) VALUE "ABCD".
01 OBJ-OUT USAGE OBJECT REFERENCE.
PROCEDURE DIVISION.
    IF SELF = SELF
        CONTINUE
    END-IF
    INVOKE SUPER "BASEM" USING BY CONTENT X X RETURNING X
    MOVE SUPER::"BASEM"(BY VALUE X, "LIT1") TO X
    INVOKE C-ACT-REF "OBJM"
    INVOKE SELF "OBJM"
    GOBACK.
END METHOD OBJM.
METHOD-ID. ONLYCLASSREPO.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS PBASE.
PROCEDURE DIVISION.
    GOBACK.
END METHOD ONLYCLASSREPO.
END OBJECT.
END CLASS CHILDCLS.

IDENTIFICATION DIVISION.
PROGRAM-ID. CALLER.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS PBASE
    INTERFACE IPARENT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H USAGE OBJECT REFERENCE PBASE.
01 HI USAGE OBJECT REFERENCE IPARENT.
01 HU USAGE OBJECT REFERENCE UNMAPPEDCLS.
01 X PIC X(4) VALUE "1234".
01 R PIC X(4).
01 IR PIC 9(4) COMP-5.
01 DYN PIC X(8) VALUE "BASEM".
PROCEDURE DIVISION.
    INVOKE PBASE "NEW" RETURNING H
    INVOKE CHILDCLS "NEW" RETURNING H
    INVOKE H DYN USING BY CONTENT X BY REFERENCE "LIT"
    INVOKE H "BASEM" USING BY CONTENT X OMITTED
    INVOKE HU "ANYM"
    MOVE H::"BASEM"(X, X) TO R
    MOVE H::DYN(X) TO R
    MOVE HI::"IMETH"(X) TO IR
    STOP RUN.
"#;

    /// COBOL fixture for Phase-2 OO procedure/method diagnostics (`RETURNING`, `WrongFunction`, `VOIDM`).
    const OO_PROC_ERR_SRC: &str = r#"
IDENTIFICATION DIVISION.
INTERFACE-ID. IUNMAPPED_BASE.
END INTERFACE IUNMAPPED_BASE.

IDENTIFICATION DIVISION.
INTERFACE-ID. IUNMAPPED_CHILD INHERITS IUNMAPPED_BASE.
END INTERFACE IUNMAPPED_CHILD.

IDENTIFICATION DIVISION.
FUNCTION-ID. FNCONFLICT.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9(4) COMP-5.
PROCEDURE DIVISION RETURNING R.
    MOVE 1 TO R
    GOBACK.
END FUNCTION FNCONFLICT.

IDENTIFICATION DIVISION.
CLASS-ID. CPROC.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. SET PROPERTY PVAL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 BAD-RET PIC 99.
LINKAGE SECTION.
01 V-IN PIC 99.
PROCEDURE DIVISION USING V-IN RETURNING BAD-RET.
    GOBACK.
END METHOD.
END FACTORY.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. VOIDM.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 OBJ-OUT USAGE OBJECT REFERENCE.
LINKAGE SECTION.
01 A1 PIC X(4).
PROCEDURE DIVISION USING A1.
    INVOKE ACTIVE-CLASS "NEW" RETURNING OBJ-OUT
    IF SUPER = SELF
        CONTINUE
    END-IF
    MOVE SELF::"VOIDM"(A1) TO A1
    GOBACK.
END METHOD VOIDM.
END OBJECT.
END CLASS CPROC.

IDENTIFICATION DIVISION.
PROGRAM-ID. PROCERR.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS CPROC
    CLASS BADCLS AS "FNCONFLICT".
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H USAGE OBJECT REFERENCE CPROC.
01 HB USAGE OBJECT REFERENCE BADCLS.
01 GRP-O.
   05 H-Q USAGE OBJECT REFERENCE CPROC.
01 H-ARR USAGE OBJECT REFERENCE CPROC OCCURS 2.
01 X PIC X(4) VALUE "1234".
PROCEDURE DIVISION.
    INVOKE SELF "NOPE"
    INVOKE SUPER "NOPE"
    INVOKE BADCLS "NOPE" USING OMITTED BY VALUE X BY REFERENCE X RETURNING X
    MOVE BADCLS::"NOPE"(X) TO X
    INVOKE HB "NOPE"
    INVOKE H "VOIDM"
    INVOKE H "VOIDM" USING OMITTED
    INVOKE H "VOIDM" USING X X RETURNING X
    INVOKE H "UNKNOWNCALL"
    INVOKE H-Q OF GRP-O "VOIDM" USING X
    INVOKE H-ARR(1) "VOIDM" USING X
    INVOKE X(1:2) "VOIDM"
    INVOKE ADDRESS OF X "VOIDM"
    INVOKE (1 + 2) "VOIDM"
    STOP RUN.
"#;

    /// COBOL fixture for Phase-1 `DISPLAY SELF` / `DISPLAY H` / `SET H TO SELF` errors.
    const OO_P1_STMT_ERR_SRC: &str = r#"
IDENTIFICATION DIVISION.
CLASS-ID. CDISP.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. MD.
PROCEDURE DIVISION.
    DISPLAY SELF
    GOBACK.
END METHOD MD.
END OBJECT.
END CLASS CDISP.

IDENTIFICATION DIVISION.
PROGRAM-ID. PDISP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H USAGE OBJECT REFERENCE.
01 X PIC X(4).
PROCEDURE DIVISION.
    DISPLAY H
    SET H TO SELF
    MOVE UNDEFOBJ::"M"(X) TO X
    STOP RUN.
"#;

    /// COBOL fixture for Phase-1 duplicate/modifier/repository/cyclic `INHERITS` diagnostics.
    const OO_ERR_SRC: &str = r#"
IDENTIFICATION DIVISION.
FUNCTION-ID. FNCONFLICT.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9(4) COMP-5.
PROCEDURE DIVISION RETURNING R.
    GOBACK.
END FUNCTION FNCONFLICT.

IDENTIFICATION DIVISION.
INTERFACE-ID. IP1.
END INTERFACE IP1.

IDENTIFICATION DIVISION.
INTERFACE-ID. IP1.
END INTERFACE IP1.

IDENTIFICATION DIVISION.
CLASS-ID. P1 FINAL FINAL ABSTRACT.
END CLASS P1.

IDENTIFICATION DIVISION.
CLASS-ID. P1 ABSTRACT ABSTRACT FINAL.
END CLASS P1.

IDENTIFICATION DIVISION.
CLASS-ID. MOD1 PUBLIC PUBLIC INTERNAL PARTIAL PARTIAL INHERITS P1, P1, UNREGP, GHOSTC.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS P1
    CLASS GHOSTC
    CLASS BADCLS AS "FNCONFLICT"
    INTERFACE BADIF AS "FNCONFLICT"
    INTERFACE GHOSTIF.
END CLASS MOD1.

IDENTIFICATION DIVISION.
CLASS-ID. MOD2 INTERNAL INTERNAL PUBLIC INHERITS MOD2.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS MOD2.
END CLASS MOD2.

IDENTIFICATION DIVISION.
CLASS-ID. CYCA INHERITS CYCB.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS CYCB.
END CLASS CYCA.

IDENTIFICATION DIVISION.
CLASS-ID. CYCB INHERITS CYCA.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS CYCA.
END CLASS CYCB.
"#;

    /// Exercises OO class/interface modifiers, repository conflicts, cycles, properties, and `INVOKE` / `::`.
    #[test]
    fn oo_modifiers_inheritance_cycles_properties_and_invoke_diagnostics() {
        let mut d_rule = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = d_rule.feature_rules.insert(
            coblang_diag::FeatureRuleKey::OoCobol,
            FeatureDisposition::Ok,
        );
        must(oo_supported_in_dialect(&d_rule));
        let _ignored = d_rule.feature_rules.insert(
            coblang_diag::FeatureRuleKey::OoCobol,
            FeatureDisposition::Unconformable,
        );
        must(!oo_supported_in_dialect(&d_rule));

        let (gnu_msgs, _) =
            compile_with_cfg(GNU_CLS_SRC, &DialectConfig::for_dialect(Dialect::Gnu));
        must(
            gnu_msgs
                .iter()
                .any(|m| m.contains("object-oriented COBOL is not supported")),
        );

        let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
        let (_, valid_hir) = compile_with_cfg(OO_VALID_SRC, &d2023);
        must(valid_hir.is_some());

        let (proc_msgs, _) = compile_with_cfg(OO_PROC_ERR_SRC, &d2023);
        must(
            proc_msgs
                .iter()
                .any(|m| m.contains("RETURNING item is not defined in LINKAGE SECTION")),
        );
        must(
            proc_msgs
                .iter()
                .any(|m| m.contains("CLASS or INTERFACE expected")),
        );

        let (p1_msgs, _) = compile_with_cfg(OO_P1_STMT_ERR_SRC, &d2023);
        must(!p1_msgs.is_empty());

        let (oo_msgs, _) = compile_with_cfg(OO_ERR_SRC, &d2023);
        must(
            oo_msgs
                .iter()
                .any(|m| m.contains("redefinition of class ID")),
        );
        must(
            oo_msgs
                .iter()
                .any(|m| m.contains("redefinition of interface ID")),
        );
        must(oo_msgs.iter().any(|m| m.contains("duplicate FINAL clause")));
        must(oo_msgs.iter().any(|m| m.contains("cyclically inheriting")));
    }

    /// COBOL fixture for valid `XML`/`JSON` generation, parsing, `88` booleans, and `$SET DPC-IN-DATA`.
    const MARKUP_VALID_SRC: &str = r#"
      >>SET DPC-IN-DATA "XML"
IDENTIFICATION DIVISION.
PROGRAM-ID. MKP.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    DECIMAL-POINT IS COMMA.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DOC-BUF PIC X(256).
01 ENC-CODE PIC 9(4) COMP-5 VALUE 1208.
01 SCHEMA-BUF PIC X(32) VALUE SPACES.
01 REC.
   05 ZZ-INVALID-MARKUP-SRC PIC X.
   05 FLD-A PIC X(4) VALUE "ABCD".
   05 FLD-N PIC 99V99 VALUE 12,34.
   05 FLD-B1 PIC X VALUE "T".
      88 IS-B1 VALUE "T" WHEN SET TO FALSE IS "F".
   05 FLD-B2 PIC 9 VALUE 1.
      88 IS-B2 VALUE 1 WHEN SET TO FALSE IS ZERO.
   05 FLD-B3 PIC X VALUE " ".
      88 IS-B3 VALUE SPACE WHEN SET TO FALSE IS HIGH-VALUE.
   05 FLD-B4 PIC X VALUE "Y".
      88 IS-B4 VALUE "Y".
   66 REN-A RENAMES FLD-A.
PROCEDURE DIVISION.
MAIN-P.
    XML GENERATE DOC-BUF FROM REC
        COUNT IN ENC-CODE
        WITH ENCODING ENC-CODE
        NAMESPACE IS DOC-BUF
        NAME OF FLD-A IS OMITTED
        NAME OF ZZ-INVALID-MARKUP-SRC IS "NOPE"
        TYPE OF ZZ-INVALID-MARKUP-SRC IS ATTRIBUTE
        SUPPRESS ZZ-INVALID-MARKUP-SRC
        SUPPRESS EVERY ELEMENT WHEN ZERO
        SUPPRESS EVERY NUMERIC ATTRIBUTE WHEN ZERO
        SUPPRESS EVERY NONNUMERIC CONTENT WHEN SPACE
        SUPPRESS EVERY WHEN LOW-VALUE
    JSON GENERATE DOC-BUF FROM REC
        COUNT IN ENC-CODE
        NAME OF FLD-A OF REC IS OMITTED
        CONVERTING FLD-B1 TO JSON BOOLEAN
            ALSO FLD-B1 TO JSON BOOLEAN USING IS-B1
            ALSO FLD-B2 TO JSON BOOLEAN USING IS-B2
            ALSO FLD-B3 TO JSON BOOLEAN USING IS-B3
            ALSO FLD-B4 TO JSON BOOLEAN USING IS-B4
            ALSO ZZ-INVALID-MARKUP-SRC TO JSON BOOLEAN
        SUPPRESS EVERY NUMERIC ELEMENT WHEN ZERO
    JSON PARSE DOC-BUF INTO REC
        WITH DETAIL
        NAME OF FLD-A IS OMITTED
        SUPPRESS FLD-B2
        CONVERTING FLD-B1 FROM JSON BOOLEAN USING IS-B1
            ALSO FLD-B4 FROM JSON BOOLEAN USING DOC-BUF
            ALSO FLD-B4 FROM JSON BOOLEAN USING "Y" AND "N"
            ALSO ZZ-INVALID-MARKUP-SRC FROM JSON BOOLEAN
    COPY MKPCPY.
    >>SET DPC-IN-DATA "JSON"
    XML GENERATE DOC-BUF FROM REC WITH XML-DECLARATION WITH ATTRIBUTES
        NAMESPACE IS "http://example.com"
        NAMESPACE-PREFIX IS "ns"
        TYPE OF FLD-N IS ELEMENT
    JSON GENERATE DOC-BUF FROM REC
    JSON PARSE DOC-BUF INTO REC
    XML PARSE DOC-BUF
        WITH ENCODING ENC-CODE
        VALIDATING WITH SCHEMA-BUF
        PROCESSING PROCEDURE H-P
    GOBACK.
H-P.
    CONTINUE.
"#;

    /// COBOL fixture for Phase-2 `XML GENERATE` validation diagnostics.
    const XML_VAL_ERR_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. XMLVAL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DOC-BUF PIC X(256).
01 CNT-P PIC 99PP.
01 CNT-DEC PIC 99V99.
01 CNT-ALP PIC X(4).
01 NS-NUM PIC 9(4) VALUE 1234.
01 OUT-SIDE PIC X(4) VALUE "OUT".
   88 IS-OUT VALUE "OUT".
01 IGNORED-G.
   05 FILLER PIC X(4).
   05 PTR-CH USAGE POINTER.
   05 PFP-CH USAGE PROGRAM-POINTER.
01 DUP-G.
   05 SUB1.
      10 DUP-LEAF PIC X(2).
   05 SUB2.
      10 DUP-LEAF PIC X(2).
01 ATTR-NONE-G.
   05 FILLER PIC X(2).
   05 SUB-ONLY.
      10 LEAF-E PIC X(2).
   05 OCC-CH PIC X(2) OCCURS 2.
   05 TYPED-EL PIC X(2).
01 MAIN-G.
   05 CH-A PIC X(4).
   05 CH-R REDEFINES CH-A PIC X(4).
   05 PTR-IN-MAIN USAGE POINTER.
   05 CH-SUBG.
      10 CH-IN PIC X(2).
   05 CH-BIN PIC 9(4) COMP-5.
   05 CH-DEC PIC 99V99.
   05 CH-FLT USAGE COMP-1.
   66 MAIN-REN RENAMES CH-A.
PROCEDURE DIVISION.
P-ENTRY.
    XML GENERATE DOC-BUF FROM MAIN-G(1:2)
        COUNT IN CNT-P
        NAMESPACE IS SPACES
        NAMESPACE-PREFIX IS ZERO
    XML GENERATE DOC-BUF FROM MAIN-REN
        COUNT IN CNT-DEC
        NAMESPACE IS "bad <uri>"
        NAMESPACE-PREFIX IS "bad:pfx"
    XML GENERATE DOC-BUF FROM IGNORED-G
        COUNT IN CNT-ALP
        NAMESPACE IS 123
        NAMESPACE-PREFIX IS 456
    XML GENERATE DOC-BUF FROM DUP-G
        NAMESPACE IS NS-NUM
        NAMESPACE-PREFIX IS NS-NUM
    XML GENERATE DOC-BUF FROM DUP-G
        NAMESPACE IS UNDEF-NS
        NAMESPACE-PREFIX IS IS-OUT
    XML GENERATE DOC-BUF FROM DUP-G
        NAMESPACE IS FUNCTION TRIM(OUT-SIDE)
    XML GENERATE DOC-BUF FROM ATTR-NONE-G
        WITH ATTRIBUTES
        TYPE OF TYPED-EL IS ELEMENT
    XML GENERATE DOC-BUF FROM ATTR-NONE-G
        WITH ATTRIBUTES
        TYPE OF TYPED-EL IS ATTRIBUTE
    XML GENERATE DOC-BUF FROM MAIN-G
        NAME OF MAIN-G IS "1bad"
        NAME OF CH-IN IS "ok"
        NAME OF CH-A OF MAIN-G IS "ok"
        NAME OF OUT-SIDE IS "ok"
        NAME OF IS-OUT IS "ok"
        NAME OF CH-R IS "ok"
        NAME OF PTR-IN-MAIN IS "ok"
        NAME OF P-ENTRY IS "ok"
        NAME OF UNDEF-SUB IS "ok"
        TYPE OF CH-SUBG IS CONTENT
        TYPE OF OUT-SIDE IS ATTRIBUTE
        TYPE OF CH-R IS ATTRIBUTE
        TYPE OF PTR-IN-MAIN IS ATTRIBUTE
        TYPE OF UNDEF-SUB IS ATTRIBUTE
        SUPPRESS CH-SUBG WHEN SPACE
        SUPPRESS OUT-SIDE
        SUPPRESS CH-R
        SUPPRESS UNDEF-SUB
        SUPPRESS CH-A WHEN LOW-VALUE
        SUPPRESS CH-BIN WHEN SPACE
        SUPPRESS CH-BIN WHEN LOW-VALUE
        SUPPRESS CH-DEC WHEN HIGH-VALUE
        SUPPRESS CH-FLT WHEN LOW-VALUE
        SUPPRESS CH-A(1:1)
    GOBACK.
"#;

    /// COBOL fixture for undefined `XML`/`JSON` destination, source, condition, and procedure targets.
    const MARKUP_UNDEF_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. MKPERR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DOC-BUF PIC X(64).
01 REC.
   05 FLD-A PIC X(4).
PROCEDURE DIVISION.
    JSON GENERATE DOC-BUF FROM REC
        CONVERTING FLD-A TO JSON BOOLEAN USING UNDEF-COND
    XML GENERATE UNDEF-DST FROM UNDEF-SRC
        NAME OF FLD-A IS "x"
        TYPE OF FLD-A IS ELEMENT
        SUPPRESS FLD-A
    XML GENERATE DOC-BUF FROM ZZ-INVALID-MARKUP-SRC
    JSON GENERATE UNDEF-DST FROM UNDEF-SRC
    JSON PARSE DOC-BUF INTO UNDEF-DST
    XML PARSE DOC-BUF PROCESSING PROCEDURE UNDEF-PROC
    GOBACK.
"#;

    /// Exercises `XML`/`JSON` options, `88`-level booleans, `66 RENAMES`, `$SET DPC-IN-DATA`, and helpers.
    #[test]
    fn xml_json_encoding_validating_suppress_booleans_dpc_and_helpers() {
        let mut d_compat = DialectConfig::for_dialect(Dialect::Gnu);
        d_compat.xml_parse_mode = XmlParseMode::Compat;
        d_compat.dpc_in_data = DpcInDataMode::All;

        let (_, hir_opt) = compile_with_cfg(MARKUP_VALID_SRC, &d_compat);
        must(hir_opt.is_some());
        let (_, xmlss_hir) =
            compile_with_cfg(MARKUP_VALID_SRC, &DialectConfig::for_dialect(Dialect::Gnu));
        must(xmlss_hir.is_some());

        let (xv_msgs, _) = compile_with_cfg(XML_VAL_ERR_SRC, &d_compat);
        for needle in [
            "`COUNT IN` item may not have `P` scaling",
            "all children of `XML GENERATE` input record are ignored",
            "non-unique names",
            "no attributes can be generated",
        ] {
            must(xv_msgs.iter().any(|m| m.contains(needle)));
        }
        collect_xml_tree_stats(
            DataItemId::new(9999),
            0,
            &[],
            &mut 0,
            &mut false,
            &mut BTreeSet::new(),
            &mut false,
        );

        let (err_msgs, _) = compile_with_cfg(MARKUP_UNDEF_SRC, &d_compat);
        must(!err_msgs.is_empty());

        let mut interner = SymbolInterner::new();
        let sym = interner.intern("42").unwrap_or(SymbolId::new(0));
        must(const_to_text(&HirConstValue::Bytes(b"Y".to_vec()), &interner) == "Y");
        let dec_c = HirConstValue::Decimal {
            sign: HirDecimalSign::UnsignedOrEmbedded,
            text: sym,
            scale: ScaleFactor::ZERO,
        };
        must(const_to_text(&dec_c, &interner) == "42");
        must(const_to_text(&HirConstValue::Figurative(HirFigurative::Zero), &interner) == "0");
        must(const_to_text(&HirConstValue::Figurative(HirFigurative::Space), &interner) == " ");
        must(
            const_to_text(
                &HirConstValue::Figurative(HirFigurative::HighValue),
                &interner,
            ) == "1",
        );

        must(!is_valid_uri_bytes(b""));
        must(!is_valid_uri_bytes(b"a<b"));
        must(is_valid_uri_bytes(b"http://example.com"));
        must(!is_valid_xml_name_bytes(b"", true));
        must(is_valid_xml_name_bytes(b":abc", true));
        must(!is_valid_xml_name_bytes(b":abc", false));
        must(is_valid_xml_name_bytes(b"_a-b.c:d\xC3\xA9", true));
        must(!is_valid_xml_name_bytes(b"_a:b", false));
        must(is_valid_xml_name_bytes(b"\xC3\xA9x", false));

        let id_expr = Expr::Literal {
            atom: coblang_syntax::ast::ValueAtom::Identifier(sym),
            span: SourceSpan::new(
                coblang_common::FileId::new(0),
                coblang_common::ByteOffset::new(0),
                coblang_common::ByteLength::new(0),
                coblang_common::ExpansionId::ROOT,
            ),
        };
        must(extract_literal_method_canon(&id_expr, &interner).as_deref() == Some("42"));

        let _ignored = hir_opt
            .into_iter()
            .flat_map(|h| h.0.programs)
            .next()
            .map(|mut prog| {
                must(prog.data_items.iter().any(is_xml_ignored_item));
                let _ignored = prog
                    .data_items
                    .iter()
                    .find(|it| !is_xml_ignored_item(it))
                    .cloned()
                    .map(|mut sample| {
                        sample.ty = HirType::ObjectRef { class_sym: None };
                        must(is_xml_ignored_item(&sample));
                        sample.ty = HirType::Pointer;
                        sample.level = LevelNumber::Renames66;
                        must(is_xml_ignored_item(&sample));
                    });
                let _ignored = is_strict_descendant(
                    DataItemId::new(9999),
                    DataItemId::new(0),
                    &prog.data_items,
                );
                prog.returning_item = Some(DataItemId::new(0));
                let _ignored = promote_oo_method_returning(&mut prog, false);
                prog.returning_item = Some(DataItemId::new(0));
                let _ignored = promote_oo_method_returning(&mut prog, true);
                prog.returning_item = Some(DataItemId::new(9999));
                must(promote_oo_method_returning(&mut prog, true) == 0);
            });
    }

    /// Exercises OO class inheritance cycle detection and method lookup helpers.
    #[test]
    fn oo_group_catalog_cycle_and_lookup_helpers() {
        let mut cyc_cat = OoGroupCatalog::default();
        for (k, p) in [("CA", "CB"), ("CB", "CA")] {
            cyc_cat.classes_by_ext.insert(
                String::from(k),
                OoTypeInfo {
                    source_name: String::from(k),
                    external_name: String::from(k),
                    parent_names: vec![String::from(p)],
                    factory_implements: Vec::new(),
                    object_implements: Vec::new(),
                    properties: BTreeMap::new(),
                    is_final: false,
                    is_abstract: false,
                    methods: BTreeMap::new(),
                    method_overloads: BTreeMap::new(),
                    object_ws_entries: Vec::new(),
                },
            );
        }
        must(cyc_cat.lookup_method("CA", "M", None).is_none());
        must(!has_inheritance_cycle("OTHER", "CA", &cyc_cat));
        let mut base_methods = BTreeMap::new();
        base_methods.insert(
            (HirOoCompartment::Object, String::from("M")),
            OoMethodSig {
                compartment: HirOoCompartment::Object,
                param_optional: Vec::new(),
                param_types: Vec::new(),
                param_strong_types: Vec::new(),
                param_oo_refs: Vec::new(),
                has_returning: false,
                return_cat: DataCategory::Pointer,
                return_ty: HirType::Pointer,
                return_strong_type: None,
                return_oo_modifiers: coblang_syntax::ast::ObjectRefModifiers::default(),
            },
        );
        cyc_cat.classes_by_ext.insert(
            String::from("CB"),
            OoTypeInfo {
                source_name: String::from("CB"),
                external_name: String::from("CB"),
                parent_names: Vec::new(),
                factory_implements: Vec::new(),
                object_implements: Vec::new(),
                properties: BTreeMap::new(),
                is_final: false,
                is_abstract: false,
                methods: base_methods,
                method_overloads: BTreeMap::new(),
                object_ws_entries: Vec::new(),
            },
        );
        must(cyc_cat.lookup_method("CA", "M", None).is_some());
        must(cyc_cat.collect_object_ws_hierarchy("CA").is_empty());
        let mk_sp = |len: u32| {
            SourceSpan::new(
                coblang_common::FileId::new(0),
                coblang_common::ByteOffset::ZERO,
                coblang_common::ByteLength::new(len),
                coblang_common::ExpansionId::ROOT,
            )
        };
        must(
            crate::lower_hir::unpack_bit_literal_chars(
                &[],
                coblang_syntax::StringPrefix::BitB,
                mk_sp(0),
            ) == vec![b'0'],
        );
        must(
            crate::lower_hir::unpack_bit_literal_chars(
                &[0x01],
                coblang_syntax::StringPrefix::BitB,
                mk_sp(4),
            ) == vec![b'1'],
        );
        must(
            crate::lower_hir::unpack_bit_literal_chars(
                &[0x00],
                coblang_syntax::StringPrefix::BitHexBX,
                mk_sp(5),
            )
            .len()
                == 4,
        );
        must(
            crate::lower_hir::unpack_bit_literal_chars(
                &[0x80],
                coblang_syntax::StringPrefix::BitB,
                mk_sp(0),
            )
            .len()
                == 8,
        );
    }

    /// COBOL fixture for `ABSTRACT` instantiation, `FACTORY` `TYPEDEF`, `FACTORY OF` receiver, and duplicate `IMPLEMENTS`.
    const OO_UNIT_EDGES_SRC: &str = r#"
IDENTIFICATION DIVISION.
INTERFACE-ID. IF-DUP.
PROCEDURE DIVISION.
METHOD-ID. IM.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 IF-WS PIC 9(4).
PROCEDURE DIVISION.
    GOBACK.
END METHOD IM.
END INTERFACE IF-DUP.

IDENTIFICATION DIVISION.
CLASS-ID. ABS-U IS ABSTRACT.
FACTORY.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 T-FAC IS TYPEDEF PIC 9(4).
01 F-VAR PIC 9(4).
PROCEDURE DIVISION.
METHOD-ID. NEW.
DATA DIVISION.
LINKAGE SECTION.
01 R USAGE OBJECT REFERENCE.
PROCEDURE DIVISION RETURNING R.
    GOBACK.
END METHOD NEW.
END FACTORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 O-VAR PIC 9(4).
PROCEDURE DIVISION.
METHOD-ID. IM.
PROCEDURE DIVISION.
    GOBACK.
END METHOD IM.
END OBJECT.
END CLASS ABS-U.

IDENTIFICATION DIVISION.
CLASS-ID. CONC-U.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    INTERFACE IF-DUP.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. NEW.
DATA DIVISION.
LINKAGE SECTION.
01 R USAGE OBJECT REFERENCE.
PROCEDURE DIVISION RETURNING R.
    GOBACK.
END METHOD NEW.
END FACTORY.
OBJECT.
IMPLEMENTS IF-DUP, IF-DUP.
PROCEDURE DIVISION.
METHOD-ID. IM.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    INTERFACE IF-DUP.
PROCEDURE DIVISION.
    GOBACK.
END METHOD IM.
END OBJECT.
END CLASS CONC-U.

IDENTIFICATION DIVISION.
PROGRAM-ID. CALL-U.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    CLASS ABS-U
    CLASS CONC-U.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H USAGE OBJECT REFERENCE.
01 HF USAGE OBJECT REFERENCE FACTORY OF CONC-U.
PROCEDURE DIVISION.
    INVOKE ABS-U "NEW" RETURNING H
    SET H TO ABS-U::"NEW"()
    SET H TO CONC-U::"NEW"()
    INVOKE HF "NEW" RETURNING H
    STOP RUN.
"#;

    /// Exercises `ABSTRACT` `NEW`, `FACTORY` `TYPEDEF`, `FACTORY OF`, duplicate `IMPLEMENTS`, and interner capacity errors.
    #[test]
    fn oo_unit_abstract_typedef_and_interner_caps() {
        let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
        let (msgs, _) = compile_with_cfg(OO_UNIT_EDGES_SRC, &d2023);
        must(msgs.iter().any(|m| m.contains("ABSTRACT CLASS")));

        let resolver = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &d2023,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let mut sm = SourceMap::new();
        let mut probe_sink = DiagnosticSink::new(WarningPolicy::new(), 200);
        let mut probe_int = SymbolInterner::new();
        let _ignored = preprocess_source_file(
            "cap.cob",
            Path::new("cap.cob"),
            OO_UNIT_EDGES_SRC,
            &pp_cfg,
            &mut sm,
            &mut probe_sink,
        )
        .ok()
        .and_then(|pp| {
            parse_preprocessed_unit(&pp, &d2023, &mut probe_int, &mut probe_sink)
                .ok()
                .inspect(|g| {
                    let base = u32::try_from(probe_int.len()).unwrap_or(0);
                    let _low =
                        crate::lower_compilation_group(g, &d2023, &mut probe_int, &mut probe_sink);
                    let top = u32::try_from(probe_int.len()).unwrap_or(base);
                    for cap in base..=top {
                        let mut capped = SymbolInterner::with_limit(cap);
                        let mut csink = DiagnosticSink::new(WarningPolicy::new(), 200);
                        let _r = parse_preprocessed_unit(&pp, &d2023, &mut capped, &mut csink)
                            .and_then(|cg| {
                                crate::lower_compilation_group(&cg, &d2023, &mut capped, &mut csink)
                            });
                    }
                })
        });
    }
}
