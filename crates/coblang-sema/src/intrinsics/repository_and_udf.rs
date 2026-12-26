//! Cohesive `repository_and_udf` submodule for `intrinsics`.

use super::arg_typecheck::{is_keyword_word_expr, validate_and_lower_fn_refmod};
use super::{
    RepositoryBuildEnv, RepositoryNameTables, ResolvedIntrinsicKind, UdfUnitSignature,
    UnitRepositoryScope,
};
use crate::lower_hir::{UnitLowerCtx, lower_expr_with_cat};
use crate::picture::{ElementaryClauses, PictureContext, compile_elementary_type};
use coblang_common::{ByteLength, ByteOffset, LevelNumber, Result, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, RelaxedSyntaxMode, SymbolInterner,
    WarningGroup, WarningPolicy,
};
use coblang_hir::{
    DataCategory, DynamicOdoPresence, HirExpr, HirExtIntrinsic, HirM12Arg, HirM12Callee,
    HirM12FunctionCall, HirType, JustifiedSpec,
};
use coblang_intrinsics::IntrinsicId;
use coblang_syntax::ast::{
    CompilationGroup, CompilationUnit, DataEntryName, FunctionCallSyntax, FunctionUnit,
    IntrinsicImportPolicy, LengthVariability, RefModSpec, RepositoryParagraph, SubscriptItem,
};
use std::collections::{BTreeMap, BTreeSet};

/// Pre-scans all top-level `FUNCTION-ID` units in `group` so forward-referenced UDF calls
/// (`PROGRAM-ID` preceding `FUNCTION-ID` in the same compilation group) know exact return types.
///
/// # Arguments
///
/// * `group` - Parsed [`CompilationGroup`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] only if symbol interning fails.
pub fn collect_group_udf_signatures(
    group: &CompilationGroup,
    dialect: &DialectConfig,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<BTreeMap<String, UdfUnitSignature>> {
    let mut global_strong = BTreeSet::new();
    for unit in &group.units {
        match unit {
            CompilationUnit::Program(pr) => {
                global_strong = crate::typecheck::collect_data_division_strong_typedefs(
                    &pr.data,
                    &global_strong,
                    interner,
                );
            }
            CompilationUnit::Function(fu) => {
                global_strong = crate::typecheck::collect_data_division_strong_typedefs(
                    &fu.data,
                    &global_strong,
                    interner,
                );
            }
            _ => {}
        }
    }
    let mut table = BTreeMap::new();
    for unit in &group.units {
        let CompilationUnit::Function(func) = unit else {
            continue;
        };
        let mut sig = build_single_udf_signature(func, dialect, interner, sink);
        let (p_strong, r_strong) = crate::typecheck::collect_unit_formal_strong_sig(
            &func.data,
            &func.procedure.header,
            &global_strong,
            interner,
        );
        sig.param_strong_types = p_strong;
        sig.return_strong_type = r_strong;
        table.insert(sig.external_key.clone(), sig);
    }
    Ok(table)
}

/// Validates a `FUNCTION-ID` unit's `LINKAGE` / `USING` / `RETURNING` headers and extracts its [`UdfUnitSignature`].
///
/// # Arguments
///
/// * `func` - Parsed [`FunctionUnit`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
pub(super) fn build_single_udf_signature(
    func: &FunctionUnit,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> UdfUnitSignature {
    let internal_name = func.function_id.name;
    let external_name = func.function_id.external_alias.unwrap_or(internal_name);
    let external_key = func.function_id.external_alias.map_or_else(
        || {
            interner
                .resolve_canonical(internal_name)
                .unwrap_or("")
                .to_owned()
        },
        |alias| {
            interner
                .resolve_original(alias)
                .unwrap_or("")
                .to_ascii_uppercase()
        },
    );

    let hdr_span = func.procedure.span.unwrap_or(func.function_id.span);
    let Some((ret_sym, ret_canon, ret_entry)) =
        resolve_udf_returning_entry(func, hdr_span, interner, sink)
    else {
        return UdfUnitSignature {
            internal_name,
            external_name,
            external_key,
            return_ty: HirType::Alphanumeric {
                byte_len: 32,
                justified: JustifiedSpec::Left,
            },
            return_cat: DataCategory::Alphanumeric,
            param_count: func.procedure.header.using_params.len(),
            param_strong_types: Vec::new(),
            return_strong_type: None,
            span: func.function_id.span,
        };
    };

    validate_udf_returning_entry(
        func, ret_entry, ret_sym, &ret_canon, hdr_span, interner, sink,
    );
    let solved_ty = estimate_entry_hir_type(ret_entry, &func.data.linkage, func, dialect, interner);
    let solved_cat = solved_ty.category();

    UdfUnitSignature {
        internal_name,
        external_name,
        external_key,
        return_ty: solved_ty,
        return_cat: solved_cat,
        param_count: func.procedure.header.using_params.len(),
        param_strong_types: Vec::new(),
        return_strong_type: None,
        span: func.function_id.span,
    }
}

/// Resolves and validates the `PROCEDURE DIVISION RETURNING` target of `func` against `LINKAGE SECTION`.
///
/// # Arguments
///
/// * `func` - Parsed [`FunctionUnit`].
/// * `hdr_span` - Diagnostic span for the `PROCEDURE DIVISION` header.
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
pub(super) fn resolve_udf_returning_entry<'a>(
    func: &'a FunctionUnit,
    hdr_span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Option<(SymbolId, String, &'a coblang_syntax::ast::DataEntry)> {
    let Some(ret_sym) = func.procedure.header.returning else {
        if func.procedure.span.is_some() {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(hdr_span),
                String::from("PROCEDURE DIVISION of a FUNCTION requires a RETURNING item"),
            ));
        }
        return None;
    };

    let ret_canon = interner.resolve_canonical(ret_sym).unwrap_or("").to_owned();
    if ret_canon == "OMITTED" {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(hdr_span),
            String::from("RETURNING clause cannot be OMITTED for a FUNCTION"),
        ));
        return None;
    }

    if func
        .procedure
        .header
        .using_params
        .iter()
        .any(|p| p.name == ret_sym)
    {
        let orig = interner
            .resolve_original(ret_sym)
            .unwrap_or(&ret_canon)
            .to_owned();
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(hdr_span),
            format!("'{orig}' USING item duplicates RETURNING item"),
        ));
    }

    let linkage_match = func
        .data
        .linkage
        .iter()
        .find(|e| e.name == DataEntryName::Named(ret_sym));
    let Some(ret_entry) = linkage_match else {
        let in_ws_or_ls = func
            .data
            .working_storage
            .iter()
            .chain(func.data.local_storage.iter())
            .any(|e| e.name == DataEntryName::Named(ret_sym));
        if in_ws_or_ls {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(hdr_span),
                String::from("RETURNING item must be defined in LINKAGE SECTION"),
            ));
        }
        return None;
    };
    Some((ret_sym, ret_canon, ret_entry))
}

/// Validates level-number, `OCCURS`, `REDEFINES`, and `ANY LENGTH` constraints on a `FUNCTION-ID` `RETURNING` item.
///
/// # Arguments
///
/// * `func` - Parsed [`FunctionUnit`].
/// * `ret_entry` - Matched `LINKAGE SECTION` [`coblang_syntax::ast::DataEntry`].
/// * `ret_sym` - `RETURNING` item [`SymbolId`].
/// * `ret_canon` - Canonical uppercase name of `ret_sym`.
/// * `hdr_span` - Diagnostic span for the `PROCEDURE DIVISION` header.
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
pub(super) fn validate_udf_returning_entry(
    func: &FunctionUnit,
    ret_entry: &coblang_syntax::ast::DataEntry,
    ret_sym: SymbolId,
    ret_canon: &str,
    hdr_span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    if !matches!(
        ret_entry.level,
        LevelNumber::Hierarchy(1) | LevelNumber::Independent77
    ) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(hdr_span),
            String::from("RETURNING item must have level 01 or 77"),
        ));
    }
    if ret_entry.occurs.is_some() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(hdr_span),
            String::from("RETURNING item should not have OCCURS"),
        ));
        let orig = interner
            .resolve_original(ret_sym)
            .unwrap_or(ret_canon)
            .to_owned();
        for sent in &func.procedure.initial_sentences {
            for st in &sent.statements {
                if let coblang_syntax::ast::Stmt::Goback { span, .. } = st {
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(*span),
                        format!("'{orig}' requires one subscript"),
                    ));
                }
            }
        }
    }
    if ret_entry.redefines.is_some() {
        let orig = interner
            .resolve_original(ret_sym)
            .unwrap_or(ret_canon)
            .to_owned();
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(hdr_span),
            format!("'{orig}' REDEFINES field not allowed as RETURNING item"),
        ));
    }
    if ret_entry.flags.length_mode != LengthVariability::Fixed {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            func.procedure.span.or(Some(ret_entry.span)),
            String::from("function RETURNING item may not be ANY LENGTH"),
        ));
    }
}

/// Computes the [`HirType`] of a `LINKAGE SECTION` `RETURNING` entry (supporting elementary `PICTURE`/`USAGE` and `01` groups).
///
/// # Arguments
///
/// * `entry` - Target `RETURNING` `DataEntry`.
/// * `linkage` - Enclosing `LINKAGE SECTION` entries.
/// * `func` - Owning [`FunctionUnit`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Shared [`SymbolInterner`].
pub(super) fn estimate_entry_hir_type(
    entry: &coblang_syntax::ast::DataEntry,
    linkage: &[coblang_syntax::ast::DataEntry],
    func: &FunctionUnit,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> HirType {
    let pic_ctx =
        PictureContext::from_special_names(&func.environment.configuration.special_names, interner);
    let pic_pair = entry
        .picture
        .and_then(|(sym, sp)| interner.resolve_original(sym).ok().map(|raw| (raw, sp)));
    let clauses = ElementaryClauses {
        raw_pic: pic_pair,
        entry_span: entry.span,
        pic_ctx,
        usage: entry.usage.as_ref(),
        sign_clause: entry.sign,
        justified: entry.justified,
        blank_zero: entry.blank_when_zero,
    };
    let mut scratch = DiagnosticSink::new(WarningPolicy::new(), 10);
    if entry.picture.is_some() | entry.usage.is_some() {
        return compile_elementary_type(&clauses, dialect, &mut scratch);
    }
    let mut group_len = 0_u32;
    let mut has_odo = false;
    let mut inside = false;
    for item in linkage {
        if std::ptr::eq(item, entry) {
            inside = true;
            continue;
        }
        if inside {
            if matches!(
                item.level,
                LevelNumber::Hierarchy(1) | LevelNumber::Independent77 | LevelNumber::Constant78
            ) {
                break;
            }
            if item.level == LevelNumber::Condition88 || item.redefines.is_some() {
                continue;
            }
            if item
                .occurs
                .as_ref()
                .is_some_and(|o| o.depending_on.is_some())
            {
                has_odo = true;
            }
            let sub_pic = item
                .picture
                .and_then(|(sym, sp)| interner.resolve_original(sym).ok().map(|raw| (raw, sp)));
            let sub_clauses = ElementaryClauses {
                raw_pic: sub_pic,
                entry_span: item.span,
                pic_ctx,
                usage: item.usage.as_ref(),
                sign_clause: item.sign,
                justified: item.justified,
                blank_zero: item.blank_when_zero,
            };
            if item.picture.is_some() | item.usage.is_some() {
                let sub_ty = compile_elementary_type(&sub_clauses, dialect, &mut scratch);
                let mult = item.occurs.as_ref().map_or(1, |o| match o.max {
                    coblang_syntax::ast::OccursUpperBound::Bounded(n) => n,
                    coblang_syntax::ast::OccursUpperBound::Unbounded => 1,
                });
                group_len = group_len.saturating_add(
                    sub_ty
                        .static_byte_size_for_target(dialect.pointer_width)
                        .saturating_mul(mult),
                );
            }
        }
    }
    HirType::Group {
        static_byte_len: group_len.max(1),
        odo_presence: if has_odo {
            DynamicOdoPresence::HasDynamicOdo
        } else {
            DynamicOdoPresence::StaticSize
        },
    }
}

/// Validates a unit's `REPOSITORY.` paragraph and builds its [`UnitRepositoryScope`].
///
/// # Arguments
///
/// * `repo` - Parsed [`RepositoryParagraph`].
/// * `env` - [`RepositoryBuildEnv`] describing unit identity, `SPECIAL-NAMES`, group UDFs/programs, and dialect.
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] only if symbol interning fails.
pub fn build_unit_repository_scope(
    repo: &RepositoryParagraph,
    env: RepositoryBuildEnv<'_>,
    interner: &mut SymbolInterner,
    sink: &mut DiagnosticSink,
) -> Result<UnitRepositoryScope> {
    let mut scope = UnitRepositoryScope::default();
    let mut tables = RepositoryNameTables::default();
    populate_repository_locales_and_intrinsics(repo, env, &mut tables, &mut scope, interner, sink);
    populate_repository_programs(repo, env, &mut tables, &mut scope, interner, sink);
    for (idx, &(fsym, falias)) in repo.functions.iter().enumerate() {
        register_repository_function_entry(
            repo,
            (idx, fsym, falias),
            env,
            &mut tables,
            &mut scope,
            interner,
            sink,
        );
    }

    if env.is_function_unit & !scope.udf_imports.contains_key(&env.current_unit_name) {
        let self_canon = interner
            .resolve_canonical(env.current_unit_name)
            .unwrap_or("")
            .to_owned();
        if let Some(sig) = env.udf_sigs.get(&self_canon) {
            let _ignored = scope.udf_imports.insert(
                env.current_unit_name,
                (sig.external_name, self_canon, synthetic_zero_span()),
            );
        }
    }

    Ok(scope)
}

/// Populates `SPECIAL-NAMES` locale flags, collision symbols, and `FUNCTION ... INTRINSIC` imports on `scope`.
///
/// # Arguments
///
/// * `repo` - Parsed [`RepositoryParagraph`].
/// * `env` - Unit [`RepositoryBuildEnv`].
/// * `tables` - Mutable [`RepositoryNameTables`] receiving `SPECIAL-NAMES` symbols.
/// * `scope` - Mutable [`UnitRepositoryScope`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
pub(super) fn populate_repository_locales_and_intrinsics(
    repo: &RepositoryParagraph,
    env: RepositoryBuildEnv<'_>,
    tables: &mut RepositoryNameTables,
    scope: &mut UnitRepositoryScope,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    for loc_decl in &env.special_names.locales {
        let lname = interner
            .resolve_original(loc_decl.locale_name)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if matches!(
            lname.as_str(),
            "ibm1140" | "cp1140" | "ebcdic" | "cp037" | "ibm037" | "cp500" | "cp1047"
        ) {
            scope.national_ebcdic = true;
        }
    }
    match &repo.intrinsics {
        IntrinsicImportPolicy::ExplicitOnly => {}
        IntrinsicImportPolicy::AllIntrinsic => {
            scope.all_intrinsics_bare = true;
        }
        IntrinsicImportPolicy::SpecificIntrinsics(_) => {
            for &(isym, isp) in &repo.intrinsic_spans {
                let canon = interner.resolve_canonical(isym).unwrap_or("");
                if lookup_intrinsic_or_ext(canon).is_none()
                    | !env.dialect.is_intrinsic_enabled(canon)
                {
                    let orig = interner.resolve_original(isym).unwrap_or(canon);
                    sink.emit(Diagnostic::error(
                        DiagnosticCode::E0004UndefinedSymbol,
                        Some(isp),
                        format!("FUNCTION '{orig}' unknown"),
                    ));
                } else {
                    scope.bare_intrinsics.insert(canon.to_owned());
                }
            }
        }
    }

    for alph in &env.special_names.alphabets {
        let _ignored = tables.special_syms.insert(alph.name);
    }
    for cls in &env.special_names.classes {
        let _ignored = tables.special_syms.insert(cls.name);
    }
    for sym_ch in &env.special_names.symbolic_chars {
        for &s in &sym_ch.names {
            let _ignored = tables.special_syms.insert(s);
        }
    }
}

/// Validates `REPOSITORY` `PROGRAM` prototype clauses and populates `scope.program_imports`.
///
/// # Arguments
///
/// * `repo` - Parsed [`RepositoryParagraph`].
/// * `env` - Unit [`RepositoryBuildEnv`].
/// * `tables` - Mutable [`RepositoryNameTables`] tracking program and external names.
/// * `scope` - Mutable [`UnitRepositoryScope`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
pub(super) fn populate_repository_programs(
    repo: &RepositoryParagraph,
    env: RepositoryBuildEnv<'_>,
    tables: &mut RepositoryNameTables,
    scope: &mut UnitRepositoryScope,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    for &(psym, palias, psp) in &repo.programs {
        let ext_orig = palias.map_or_else(
            || interner.resolve_original(psym).unwrap_or("").to_owned(),
            |al| interner.resolve_original(al).unwrap_or("").to_owned(),
        );
        let ext_key = ext_orig.to_ascii_uppercase();
        let orig = interner.resolve_original(psym).unwrap_or("");
        if let Some(prev_ext) = tables.seen_programs.get(&psym) {
            if prev_ext == &ext_key {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Redefinition,
                    Some(psp),
                    format!("duplicate REPOSITORY entry for '{orig}'"),
                ));
            } else {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(psp),
                    format!("redefinition of program name '{orig}'"),
                ));
            }
        } else if let std::collections::btree_map::Entry::Vacant(ext_vac) =
            tables.seen_ext_names.entry(ext_key.clone())
        {
            if (psym != env.current_unit_name) & !env.prog_keys.contains(&ext_key) {
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::CallParams,
                    Some(psp),
                    format!("no definition/prototype seen for PROGRAM '{orig}'"),
                ));
            }
            let _ignored = scope.program_imports.insert(psym, ext_orig);
            let _ignored = tables.seen_programs.insert(psym, ext_key);
            let _ignored = ext_vac.insert(psym);
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(psp),
                format!("external repository name '{ext_key}' already in use"),
            ));
        }
    }
    if !repo.programs.is_empty()
        && env
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::ProgramPrototypes)
            == Some(&coblang_diag::FeatureDisposition::Warning)
    {
        let warn_sp = repo
            .terminator_span
            .or_else(|| repo.programs.last().map(|p| p.2));
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Others,
            warn_sp,
            String::from("PROGRAM phrase used"),
        ));
    }
}

/// Validates and registers a single non-intrinsic `FUNCTION` declaration in `REPOSITORY.`.
///
/// # Arguments
///
/// * `repo` - Parsed [`RepositoryParagraph`].
/// * `entry` - `(index, function_sym, optional_external_alias)` triple.
/// * `env` - Unit [`RepositoryBuildEnv`].
/// * `tables` - Mutable [`RepositoryNameTables`].
/// * `scope` - Mutable [`UnitRepositoryScope`].
/// * `interner` - Shared [`SymbolInterner`].
/// * `sink` - Compiler [`DiagnosticSink`].
pub(super) fn register_repository_function_entry(
    repo: &RepositoryParagraph,
    entry: (usize, SymbolId, Option<SymbolId>),
    env: RepositoryBuildEnv<'_>,
    tables: &mut RepositoryNameTables,
    scope: &mut UnitRepositoryScope,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (idx, fsym, falias) = entry;
    let fsp = repo
        .function_spans
        .get(idx)
        .copied()
        .unwrap_or_else(synthetic_zero_span);
    let canon = interner.resolve_canonical(fsym).unwrap_or("").to_owned();
    let orig = interner.resolve_original(fsym).unwrap_or(&canon).to_owned();

    if lookup_intrinsic_or_ext(&canon).is_some() & env.dialect.is_intrinsic_enabled(&canon) {
        let err_sp = repo.terminator_span.unwrap_or(fsp);
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(err_sp),
            String::from(
                "syntax error, unexpected ., expecting intrinsic function name or INTRINSIC",
            ),
        ));
        return;
    }

    let ext_sym = falias.unwrap_or(fsym);
    let ext_key = falias.map_or_else(
        || canon.clone(),
        |al| {
            interner
                .resolve_original(al)
                .unwrap_or("")
                .to_ascii_uppercase()
        },
    );

    if tables.special_syms.contains(&fsym) | tables.seen_programs.contains_key(&fsym) {
        if tables.special_syms.contains(&fsym) & !env.udf_sigs.contains_key(&ext_key) {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::CallParams,
                Some(fsp),
                format!("no definition/prototype seen for FUNCTION '{orig}'"),
            ));
        }
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(fsp),
            format!("redefinition of '{orig}' in REPOSITORY"),
        ));
        return;
    }

    if let Some(&other_sym) = tables.seen_ext_names.get(&ext_key)
        && other_sym != fsym
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(fsp),
            format!("external repository name '{ext_key}' already in use"),
        ));
        return;
    }

    if env.is_function_unit && (fsym == env.current_unit_name) {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Redefinition,
            Some(fsp),
            String::from("prototype has same name as current function and will be ignored"),
        ));
        return;
    }

    if let Some((_, prev_ext, _)) = scope.udf_imports.get(&fsym) {
        if prev_ext == &ext_key {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Redefinition,
                Some(fsp),
                format!("duplicate REPOSITORY entry for '{orig}'"),
            ));
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(fsp),
                format!("conflicting REPOSITORY declaration for FUNCTION '{orig}'"),
            ));
        }
        return;
    }

    if !env.udf_sigs.contains_key(&ext_key) {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::CallParams,
            Some(fsp),
            format!("no definition/prototype seen for FUNCTION '{orig}'"),
        ));
    }

    let _ignored = tables.seen_ext_names.insert(ext_key.clone(), fsym);
    let _ignored = scope.udf_imports.insert(fsym, (ext_sym, ext_key, fsp));
}

/// Constructs a zero-length root [`SourceSpan`].
#[must_use]
pub(super) const fn synthetic_zero_span() -> SourceSpan {
    SourceSpan::new(
        coblang_common::FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        coblang_common::ExpansionId::ROOT,
    )
}

/// Resolves canonical uppercase `name` to [`ResolvedIntrinsicKind`] if known.
///
/// # Arguments
///
/// * `name` - Canonical uppercase function name.
#[must_use]
pub(super) fn lookup_intrinsic_or_ext(name: &str) -> Option<ResolvedIntrinsicKind> {
    if let Ok(id) = IntrinsicId::from_cobol_name(name) {
        return Some(ResolvedIntrinsicKind::Core(id));
    }
    match name {
        "CONTENT-LENGTH" => Some(ResolvedIntrinsicKind::Ext(HirExtIntrinsic::ContentLength)),
        "MONETARY-DECIMAL-POINT" => Some(ResolvedIntrinsicKind::Ext(
            HirExtIntrinsic::MonetaryDecimalPoint,
        )),
        "MONETARY-THOUSANDS-SEPARATOR" => Some(ResolvedIntrinsicKind::Ext(
            HirExtIntrinsic::MonetaryThousandsSeparator,
        )),
        "NUMERIC-DECIMAL-POINT" => Some(ResolvedIntrinsicKind::Ext(
            HirExtIntrinsic::NumericDecimalPoint,
        )),
        "NUMERIC-THOUSANDS-SEPARATOR" => Some(ResolvedIntrinsicKind::Ext(
            HirExtIntrinsic::NumericThousandsSeparator,
        )),
        _ => None,
    }
}

/// Attempts to resolve `name` to a User-Defined Function [`UdfUnitSignature`].
///
/// # Arguments
///
/// * `name` - Called function symbol.
/// * `canon` - Canonical uppercase function spelling.
/// * `syntax` - `ExplicitKeyword` vs `BareRepository`.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn try_resolve_udf_target(
    name: SymbolId,
    canon: &str,
    syntax: FunctionCallSyntax,
    ctx: &UnitLowerCtx<'_>,
) -> Option<UdfUnitSignature> {
    if let Some(&(ext_sym, ref ext_key, _)) = ctx.repo_scope.udf_imports.get(&name) {
        if let Some(sig) = ctx.udf_sigs.get(ext_key) {
            return Some(sig.clone());
        }
        if ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed {
            return Some(UdfUnitSignature {
                internal_name: name,
                external_name: ext_sym,
                external_key: ext_key.clone(),
                return_ty: HirType::Alphanumeric {
                    byte_len: 64,
                    justified: JustifiedSpec::Left,
                },
                return_cat: DataCategory::Alphanumeric,
                param_count: usize::MAX,
                param_strong_types: Vec::new(),
                return_strong_type: None,
                span: synthetic_zero_span(),
            });
        }
        return None;
    }

    if (syntax == FunctionCallSyntax::ExplicitKeyword)
        & (lookup_intrinsic_or_ext(canon).is_none() | !ctx.dialect.is_intrinsic_enabled(canon))
        && let Some(sig) = ctx.udf_sigs.get(canon)
    {
        return Some(sig.clone());
    }

    None
}

/// Validates and lowers a User-Defined Function call into `(HirExpr::M12Call, DataCategory)`.
///
/// # Arguments
///
/// * `sig` - Resolved [`UdfUnitSignature`].
/// * `orig_name` - Source spelling of the function name.
/// * `raw_args` - AST arguments.
/// * `refmod` - Optional AST [`RefModSpec`].
/// * `span` - Call expression span.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(super) fn finish_udf_call(
    sig: UdfUnitSignature,
    orig_name: &str,
    raw_args: &[SubscriptItem],
    refmod: Option<&RefModSpec>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    if sig.param_count != usize::MAX && raw_args.len() > sig.param_count {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!(
                "FUNCTION '{orig_name}' has wrong number of arguments (expected at most {}, found {})",
                sig.param_count,
                raw_args.len()
            ),
        ));
    }

    let mut hir_args = Vec::with_capacity(raw_args.len());
    for (idx, item) in raw_args.iter().enumerate() {
        let formal_strong = sig.param_strong_types.get(idx).and_then(Option::as_deref);
        match item {
            SubscriptItem::AllWildcard(sp) => {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(*sp),
                    String::from(
                        "ALL subscript is not permitted as a user-defined function argument",
                    ),
                ));
            }
            SubscriptItem::Expr(expr) => {
                if is_keyword_word_expr(expr, "OMITTED", ctx.interner) {
                    hir_args.push(HirM12Arg::Omitted);
                } else {
                    let arg_hir = lower_expr_with_cat(expr, ctx).0;
                    let actual_strong = crate::typecheck::resolve_hir_expr_strong_type(
                        &arg_hir,
                        &ctx.layout.items,
                        ctx.udf_sigs,
                        ctx.interner,
                    );
                    crate::typecheck::validate_strong_typedef_pair(
                        actual_strong.as_deref(),
                        formal_strong,
                        "FUNCTION",
                        expr.span(),
                        ctx.sink,
                    );
                    hir_args.push(HirM12Arg::Expr(arg_hir));
                }
            }
        }
    }

    let mut return_ty = sig.return_ty;
    let return_cat = sig.return_cat;
    let hir_refmod = validate_and_lower_fn_refmod(
        orig_name,
        refmod,
        true,
        Some(return_ty.static_byte_size()),
        &mut return_ty,
        return_cat,
        ctx,
    );
    let location_sym = ctx.current_location_prefix_sym();

    (
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee: HirM12Callee::UserDefined {
                external_name: sig.external_name,
            },
            args: hir_args,
            refmod: hir_refmod,
            return_ty,
            location_sym,
            span,
        })),
        return_cat,
    )
}
