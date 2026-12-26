//! Cohesive `xml_sema` submodule for `m20_xml_json_oo`.

use super::json_sema::resolve_method_ext_name;
use super::oo_classes::extract_method_sig;
use super::oo_lowering_ext::{sym_canon, sym_orig};
use super::{
    OoActiveMethodEnv, OoGroupCatalog, OoRepoBindings, OoRepoTarget, validate_and_bind_repository,
};
use crate::lower_hir::{GroupLowerEnv, UnitAstSlice, lower_unit_parts};
use crate::picture::PictureContext;
use coblang_common::{Dialect, LevelNumber, Result, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, SymbolInterner, WarningPolicy,
};
use coblang_hir::{
    DataCategory, HirDataItem, HirM20Stmt, HirOoCompartment, HirOoMethodSpec, HirProgram, HirStmt,
    HirStorageSection, HirType,
};
use coblang_syntax::ast::{
    BlankWhenZeroMode, ClassUnit, CommonVisibility, DataClauseCounts, DataDivision, DataEntry,
    DataEntryName, EnvironmentDivision, ExternalLinkage, InitialState, JustificationMode,
    MethodUnit, ProcedureDivision, ProgramAttributes, PrototypeKind, Recursivity, ResidencyKind,
    StorageLinkageFlags, SyncAlignment,
};
use std::collections::{BTreeMap, BTreeSet};

/// Infers `(DataCategory, HirType)` of a `RETURNING` item from AST `LINKAGE SECTION`.
///
/// # Arguments
///
/// * `data` - Method [`DataDivision`].
/// * `rsym` - `RETURNING` item [`SymbolId`].
/// * `interner` - Symbol interner.
pub(super) fn infer_linkage_item_type(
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
pub(super) fn try_compile_ast_entry_type(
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
pub(super) fn try_compile_direct_entry_type(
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
pub(super) fn raw_repo_ext_map(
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
pub(super) fn validate_inherits_clause(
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
pub(super) fn has_inheritance_cycle(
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
pub(super) fn lower_class_compartments(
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
pub(super) fn push_oo_method_overload_specs(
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
pub(super) fn solve_instance_template(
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
pub(super) fn wrap_entries_under_group(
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
pub(super) fn lower_one_oo_method(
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
pub(super) fn finalize_lowered_oo_method(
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
pub(super) fn promote_oo_method_returning(prog: &mut HirProgram, oo_enabled: bool) -> u32 {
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
