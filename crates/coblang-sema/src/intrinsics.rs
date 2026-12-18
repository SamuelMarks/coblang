//! Milestone M12 intrinsic function typechecker, `REPOSITORY` resolver, `ALL` table-slice
//! expander, and User-Defined Function (`FUNCTION-ID`) signature table for `coblang-sema`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    ByteLength, ByteOffset, DigitCount, LevelNumber, Result, ScaleFactor, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, RelaxedSyntaxMode, SymbolInterner,
    WarningGroup, WarningPolicy,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DataCategory, DynamicOdoPresence,
    ExceptionCheckMask, FloatBinaryWidth, FloatDecimalWidth, HirAlgebraicSpec, HirConstValue,
    HirDataItem, HirExpr, HirExtIntrinsic, HirFigurative, HirM12Arg, HirM12Callee,
    HirM12FunctionCall, HirPlace, HirRefMod, HirSliceBound, HirTableSlice, HirType, JustifiedSpec,
    NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_intrinsics::datetime::{
    ClockSnapshot, dt_formatted_current_date, dt_formatted_date, dt_formatted_datetime,
    dt_formatted_time,
};
use coblang_intrinsics::{IntrinsicId, IntrinsicReturnKind};
use coblang_syntax::ast::{
    CompilationGroup, CompilationUnit, DataEntryName, DataRef, DataRefModifier, DecimalPointKind,
    Expr, FunctionCallSyntax, FunctionUnit, IntrinsicImportPolicy, LengthVariability, RefModSpec,
    RepositoryParagraph, SubscriptItem, ValueAtom,
};

use crate::lower_hir::{UnitLowerCtx, lookup_constant_silent, lower_expr_with_cat, resolve_place};
use crate::picture::{ElementaryClauses, PictureContext, compile_elementary_type};
use crate::symbols::ResolvedSymbol;

/// Pre-collected signature of a `FUNCTION-ID` unit inside a [`CompilationGroup`].
#[derive(Debug, Clone)]
pub struct UdfUnitSignature {
    /// Internal `FUNCTION-ID` name symbol.
    pub internal_name: SymbolId,
    /// External linkage symbol (`AS "ext"` if present, else `internal_name`).
    pub external_name: SymbolId,
    /// Canonical uppercase external key used for cross-unit `REPOSITORY` binding.
    pub external_key: String,
    /// Resolved `RETURNING` [`HirType`].
    pub return_ty: HirType,
    /// Resolved `RETURNING` [`DataCategory`].
    pub return_cat: DataCategory,
    /// Expected formal parameter count (`PROCEDURE DIVISION USING ...`).
    pub param_count: usize,
    /// Per-parameter nominal `STRONG` `TYPEDEF` canonical names (`None` for non-strong parameters).
    pub param_strong_types: Vec<Option<String>>,
    /// Nominal `STRONG` `TYPEDEF` canonical name on `RETURNING`, if any.
    pub return_strong_type: Option<String>,
    /// Source span of the `FUNCTION-ID` header.
    pub span: SourceSpan,
}

/// Active per-unit `REPOSITORY` function resolution table.
#[derive(Debug, Clone, Default)]
pub struct UnitRepositoryScope {
    /// Whether `FUNCTION ALL INTRINSIC` was declared in `REPOSITORY`.
    pub all_intrinsics_bare: bool,
    /// Specific intrinsic canonical names imported without `FUNCTION`.
    pub bare_intrinsics: BTreeSet<String>,
    /// User-defined functions imported in `REPOSITORY`, mapping internal `SymbolId` to `(external_sym, external_key, span)`.
    pub udf_imports: BTreeMap<SymbolId, (SymbolId, String, SourceSpan)>,
    /// Program prototypes imported via `REPOSITORY. PROGRAM name [AS alias]`, mapping internal `SymbolId` to external name.
    pub program_imports: BTreeMap<SymbolId, String>,
    /// Whether `SPECIAL-NAMES. LOCALE` binds an IBM EBCDIC codepage (`ibm1140`, `cp037`, `cp500`, `cp1047`) for `NATIONAL` classification.
    pub national_ebcdic: bool,
}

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
fn build_single_udf_signature(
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
fn resolve_udf_returning_entry<'a>(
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
fn validate_udf_returning_entry(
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
fn estimate_entry_hir_type(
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

/// Unit and compilation-group metadata passed to [`build_unit_repository_scope`].
#[derive(Debug, Clone, Copy)]
pub struct RepositoryBuildEnv<'a> {
    /// Owning `PROGRAM-ID` or `FUNCTION-ID` symbol.
    pub current_unit_name: SymbolId,
    /// `true` when validating a `FUNCTION-ID` unit.
    pub is_function_unit: bool,
    /// Unit `SPECIAL-NAMES` paragraph (for locale and alphabet/class name collision checks).
    pub special_names: &'a coblang_syntax::ast::SpecialNamesParagraph,
    /// Pre-collected compilation-group UDF signatures.
    pub udf_sigs: &'a BTreeMap<String, UdfUnitSignature>,
    /// Pre-collected uppercase program external names across the compilation group.
    pub prog_keys: &'a BTreeSet<String>,
    /// Active [`DialectConfig`].
    pub dialect: &'a DialectConfig,
}

/// Scratch collision tables populated while validating a `REPOSITORY.` paragraph.
#[derive(Default)]
struct RepositoryNameTables {
    /// `SPECIAL-NAMES` alphabet, class, and symbolic-character symbols.
    special_syms: BTreeSet<SymbolId>,
    /// Declared `PROGRAM` symbols mapped to their uppercase external linkage names.
    seen_programs: BTreeMap<SymbolId, String>,
    /// Uppercase external repository names mapped to their owning internal [`SymbolId`].
    seen_ext_names: BTreeMap<String, SymbolId>,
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
fn populate_repository_locales_and_intrinsics(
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
fn populate_repository_programs(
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
fn register_repository_function_entry(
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

/// Returns `true` when `sym` is imported via `REPOSITORY.` as either a User-Defined Function or a
/// zero-argument intrinsic (`PI`, `E`, `CURRENT-DATE`, `EXCEPTION-*`, `MODULE-*`, `RANDOM`, etc.).
///
/// # Arguments
///
/// * `sym` - Candidate bare identifier symbol.
/// * `ctx` - Active unit lowering context.
#[must_use]
pub(crate) fn is_bare_repository_function(sym: SymbolId, ctx: &UnitLowerCtx<'_>) -> bool {
    if ctx.repo_scope.udf_imports.contains_key(&sym) {
        return true;
    }
    let canon = ctx.interner.resolve_canonical(sym).unwrap_or("");
    if !(ctx.repo_scope.all_intrinsics_bare | ctx.repo_scope.bare_intrinsics.contains(canon)) {
        return false;
    }
    let Some(kind) = lookup_intrinsic_or_ext(canon) else {
        return false;
    };
    effective_intrinsic_arity(kind).0 == 0
}

/// Constructs a zero-length root [`SourceSpan`].
#[must_use]
const fn synthetic_zero_span() -> SourceSpan {
    SourceSpan::new(
        coblang_common::FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::ZERO,
        coblang_common::ExpansionId::ROOT,
    )
}

/// Classification of an intrinsic as standard (`IntrinsicId`) vs `GnuCOBOL` extension (`HirExtIntrinsic`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ResolvedIntrinsicKind {
    /// Standard `coblang_intrinsics::IntrinsicId`.
    Core(IntrinsicId),
    /// `GnuCOBOL` locale/pointer extension intrinsic.
    Ext(HirExtIntrinsic),
}

/// Resolves canonical uppercase `name` to [`ResolvedIntrinsicKind`] if known.
///
/// # Arguments
///
/// * `name` - Canonical uppercase function name.
#[must_use]
fn lookup_intrinsic_or_ext(name: &str) -> Option<ResolvedIntrinsicKind> {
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

/// Lowers an AST `Expr::FunctionCall` (`FUNCTION name(...)` or bare `REPOSITORY` call) into `(HirExpr, DataCategory)`.
///
/// # Arguments
///
/// * `name` - Function symbol ID.
/// * `syntax` - `ExplicitKeyword` vs `BareRepository`.
/// * `raw_args` - AST [`SubscriptItem`] argument list.
/// * `refmod` - Optional AST [`RefModSpec`].
/// * `span` - Full call expression [`SourceSpan`].
/// * `ctx` - Active [`UnitLowerCtx`].
pub(crate) fn lower_m12_function_call(
    name: SymbolId,
    syntax: FunctionCallSyntax,
    raw_args: &[SubscriptItem],
    refmod: Option<&RefModSpec>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    let Ok(canon_ref) = ctx.interner.resolve_canonical(name) else {
        let fallback_args = raw_args
            .iter()
            .map(|a| match a {
                SubscriptItem::Expr(e) => lower_expr_with_cat(e, ctx).0,
                SubscriptItem::AllWildcard(sp) => HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Zero),
                    span: *sp,
                },
            })
            .collect();
        return (
            HirExpr::CallFunction {
                name,
                args: fallback_args,
                span,
            },
            DataCategory::Numeric,
        );
    };
    let canon = canon_ref.to_owned();
    let orig = ctx
        .interner
        .resolve_original(name)
        .unwrap_or(&canon)
        .to_owned();

    if let Some(udf_res) = try_resolve_udf_target(name, &canon, syntax, ctx) {
        return finish_udf_call(udf_res, &orig, raw_args, refmod, span, ctx);
    }

    if let Some(fp_res) =
        crate::cobol2014::try_lower_fn_ptr_invocation(name, raw_args, refmod, span, ctx)
    {
        return fp_res;
    }

    let Some(intr_kind) = lookup_intrinsic_or_ext(&canon) else {
        let msg = if ctx.repo_scope.udf_imports.contains_key(&name) {
            format!("no definition/prototype seen for FUNCTION '{orig}'")
        } else {
            format!("FUNCTION '{orig}' unknown")
        };
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(span),
            msg,
        ));
        return dummy_fn_result(span);
    };

    if !ctx.dialect.is_intrinsic_enabled(&canon) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(span),
            format!("FUNCTION '{orig}' unknown"),
        ));
        return dummy_fn_result(span);
    }

    if (syntax == FunctionCallSyntax::BareRepository)
        && !ctx.repo_scope.all_intrinsics_bare
        && !ctx.repo_scope.bare_intrinsics.contains(&canon)
        && !ctx.dialect.is_bare_intrinsic_imported(&canon)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0004UndefinedSymbol,
            Some(span),
            format!("'{orig}' is not defined"),
        ));
        return dummy_fn_result(span);
    }

    lower_resolved_intrinsic(intr_kind, &orig, raw_args, refmod, span, ctx)
}

/// Attempts to resolve `name` to a User-Defined Function [`UdfUnitSignature`].
///
/// # Arguments
///
/// * `name` - Called function symbol.
/// * `canon` - Canonical uppercase function spelling.
/// * `syntax` - `ExplicitKeyword` vs `BareRepository`.
/// * `ctx` - Active [`UnitLowerCtx`].
fn try_resolve_udf_target(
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
fn finish_udf_call(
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

/// Validates arity, argument categories, special keyword modifiers, format literals, `ALL` slices,
/// and reference modification for a resolved intrinsic call.
///
/// # Arguments
///
/// * `intr_kind` - Core vs extension intrinsic selector.
/// * `orig` - Original source spelling of the intrinsic name.
/// * `raw_args` - AST argument list.
/// * `refmod` - Optional AST [`RefModSpec`].
/// * `span` - Call [`SourceSpan`].
/// * `ctx` - Active [`UnitLowerCtx`].
fn lower_resolved_intrinsic(
    intr_kind: ResolvedIntrinsicKind,
    orig: &str,
    raw_args: &[SubscriptItem],
    refmod: Option<&RefModSpec>,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> (HirExpr, DataCategory) {
    let (min_a, max_a) = effective_intrinsic_arity_for_dialect(intr_kind, ctx.dialect.base_dialect);
    let argc = raw_args.len();
    let bad_sub_pairs = match intr_kind {
        ResolvedIntrinsicKind::Core(IntrinsicId::Substitute) => {
            let non_mod_count = raw_args
                .iter()
                .skip(1)
                .filter(|item| {
                    !matches!(
                        item,
                        SubscriptItem::Expr(e)
                            if is_keyword_word_expr(e, "ANYCASE", ctx.interner)
                                || is_keyword_word_expr(e, "FIRST", ctx.interner)
                                || is_keyword_word_expr(e, "LAST", ctx.interner)
                    )
                })
                .count();
            non_mod_count < 2 || !non_mod_count.is_multiple_of(2)
        }
        ResolvedIntrinsicKind::Core(IntrinsicId::SubstituteCase) => argc.is_multiple_of(2),
        _ => false,
    };
    if !(min_a..=max_a).contains(&argc) || bad_sub_pairs {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("FUNCTION '{orig}' has wrong number of arguments"),
        ));
        return dummy_fn_result(span);
    }

    let mut hir_args = Vec::with_capacity(argc + 2);
    for (idx, item) in raw_args.iter().enumerate() {
        match item {
            SubscriptItem::AllWildcard(sp) => {
                hir_args.push(HirM12Arg::Expr(HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Zero),
                    span: *sp,
                }));
            }
            SubscriptItem::Expr(expr) => {
                lower_single_intrinsic_arg(intr_kind, orig, idx, expr, &mut hir_args, ctx);
            }
        }
    }

    validate_formatted_datetime_args(intr_kind, orig, raw_args, span, ctx);

    let (mut return_ty, return_cat, static_len_opt, allows_refmod) =
        compute_intrinsic_return_type(intr_kind, &hir_args, ctx.interner);
    append_intrinsic_dialect_markers(intr_kind, return_cat, &mut hir_args, ctx);
    let hir_refmod = validate_and_lower_fn_refmod(
        orig,
        refmod,
        allows_refmod,
        static_len_opt,
        &mut return_ty,
        return_cat,
        ctx,
    );
    let callee = match intr_kind {
        ResolvedIntrinsicKind::Core(id) => HirM12Callee::Intrinsic {
            abi_code: id.to_abi_code(),
        },
        ResolvedIntrinsicKind::Ext(ext) => HirM12Callee::ExtIntrinsic(ext),
    };
    let location_sym = ctx.current_location_prefix_sym();

    (
        HirExpr::M12Call(Box::new(HirM12FunctionCall {
            callee,
            args: hir_args,
            refmod: hir_refmod,
            return_ty,
            location_sym,
            span,
        })),
        return_cat,
    )
}

/// Injects hidden `__M12_FULL__`, `__NAT_EBCDIC__`, and `__ISO2023__` keyword markers onto `hir_args`.
///
/// # Arguments
///
/// * `intr_kind` - Resolved intrinsic kind.
/// * `return_cat` - Computed return [`DataCategory`].
/// * `hir_args` - Lowered argument vector to augment.
/// * `ctx` - Active [`UnitLowerCtx`].
fn append_intrinsic_dialect_markers(
    intr_kind: ResolvedIntrinsicKind,
    return_cat: DataCategory,
    hir_args: &mut Vec<HirM12Arg>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let needs_full_m12 = match intr_kind {
        ResolvedIntrinsicKind::Core(IntrinsicId::Trim) => {
            return_cat == DataCategory::National
                || hir_args
                    .iter()
                    .skip(1)
                    .any(|a| !matches!(a, HirM12Arg::Keyword(_)))
        }
        ResolvedIntrinsicKind::Core(IntrinsicId::HexOf) => ctx.repo_scope.national_ebcdic,
        _ => false,
    };
    if needs_full_m12 {
        let full_sym = ctx.interner.intern("__M12_FULL__").unwrap_or(ctx.unit_name);
        hir_args.insert(0, HirM12Arg::Keyword(full_sym));
    }
    if ctx.repo_scope.national_ebcdic
        & matches!(
            intr_kind,
            ResolvedIntrinsicKind::Core(IntrinsicId::Convert | IntrinsicId::HexOf)
        )
    {
        let eb_sym = ctx
            .interner
            .intern("__NAT_EBCDIC__")
            .unwrap_or(ctx.unit_name);
        hir_args.push(HirM12Arg::Keyword(eb_sym));
    }
    if ctx.dialect.internal_charset == coblang_diag::InternalCharsetMode::Ebcdic
        && matches!(
            intr_kind,
            ResolvedIntrinsicKind::Core(IntrinsicId::FindString | IntrinsicId::Substitute)
        )
    {
        let eb_exec = ctx
            .interner
            .intern("__EBCDIC_EXEC__")
            .unwrap_or(ctx.unit_name);
        hir_args.push(HirM12Arg::Keyword(eb_exec));
    }
    if ctx.dialect.base_dialect == coblang_common::Dialect::Cobol2023
        && matches!(
            intr_kind,
            ResolvedIntrinsicKind::Core(
                IntrinsicId::Sqrt
                    | IntrinsicId::FormattedTime
                    | IntrinsicId::FormattedDatetime
                    | IntrinsicId::ExceptionStatement
                    | IntrinsicId::ExceptionStatus
            )
        )
    {
        let iso_sym = ctx.interner.intern("__ISO2023__").unwrap_or(ctx.unit_name);
        hir_args.push(HirM12Arg::Keyword(iso_sym));
    }
}

/// Returns `(min_args, max_args)` accounting for dialect-specific `GnuCOBOL`/ISO 2023 modifiers.
///
/// # Arguments
///
/// * `intr_kind` - Resolved intrinsic kind.
/// * `dialect` - Base [`coblang_common::Dialect`].
#[must_use]
fn effective_intrinsic_arity_for_dialect(
    intr_kind: ResolvedIntrinsicKind,
    dialect: coblang_common::Dialect,
) -> (usize, usize) {
    if intr_kind == ResolvedIntrinsicKind::Core(IntrinsicId::Trim)
        && dialect == coblang_common::Dialect::Cobol2023
    {
        return (1, usize::MAX);
    }
    effective_intrinsic_arity(intr_kind)
}

/// Returns `(min_args, max_args)` accounting for optional `GnuCOBOL`/ISO trailing keyword modifiers.
///
/// # Arguments
///
/// * `intr_kind` - Resolved intrinsic kind.
#[must_use]
fn effective_intrinsic_arity(intr_kind: ResolvedIntrinsicKind) -> (usize, usize) {
    match intr_kind {
        ResolvedIntrinsicKind::Core(IntrinsicId::ModuleId) => (0, 1),
        ResolvedIntrinsicKind::Core(IntrinsicId::Convert | IntrinsicId::FormattedTime) => (2, 4),
        ResolvedIntrinsicKind::Core(
            IntrinsicId::FormattedCurrentDate
            | IntrinsicId::Length
            | IntrinsicId::ByteLength
            | IntrinsicId::Char
            | IntrinsicId::Ord,
        ) => (1, 2),
        ResolvedIntrinsicKind::Core(IntrinsicId::FormattedDatetime) => (3, 5),
        ResolvedIntrinsicKind::Core(IntrinsicId::FindString) => (2, 6),
        ResolvedIntrinsicKind::Core(id) => id.arity_bounds(),
        ResolvedIntrinsicKind::Ext(HirExtIntrinsic::ContentLength) => (1, 1),
        ResolvedIntrinsicKind::Ext(
            HirExtIntrinsic::MonetaryDecimalPoint
            | HirExtIntrinsic::MonetaryThousandsSeparator
            | HirExtIntrinsic::NumericDecimalPoint
            | HirExtIntrinsic::NumericThousandsSeparator,
        ) => (0, 0),
    }
}

/// Lowers and validates a single positional argument `expr` at index `idx` of `intr_kind`.
///
/// # Arguments
///
/// * `intr_kind` - Target intrinsic.
/// * `orig_fn` - Display name of the intrinsic.
/// * `idx` - 0-based argument position.
/// * `expr` - AST argument expression.
/// * `out` - Output [`HirM12Arg`] buffer.
/// * `ctx` - Active [`UnitLowerCtx`].
fn lower_single_intrinsic_arg(
    intr_kind: ResolvedIntrinsicKind,
    orig_fn: &str,
    idx: usize,
    expr: &Expr,
    out: &mut Vec<HirM12Arg>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if is_keyword_word_expr(expr, "OMITTED", ctx.interner) {
        out.push(HirM12Arg::Omitted);
        return;
    }

    if let Some(kw_sym) = try_extract_intrinsic_keyword(intr_kind, idx, expr, ctx) {
        if ctx.interner.resolve_canonical(kw_sym).ok() == Some("SYSTEM-OFFSET")
            && matches!(
                (intr_kind, idx),
                (ResolvedIntrinsicKind::Core(IntrinsicId::FormattedTime), 3)
                    | (
                        ResolvedIntrinsicKind::Core(IntrinsicId::FormattedDatetime),
                        4
                    )
            )
            && !matches!(out.last(), Some(HirM12Arg::Omitted))
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(expr.span()),
                String::from("cannot specify offset and SYSTEM-OFFSET at the same time"),
            ));
        }
        out.push(HirM12Arg::Keyword(kw_sym));
        return;
    }

    if matches!(
        intr_kind,
        ResolvedIntrinsicKind::Core(
            IntrinsicId::HighestAlgebraic
                | IntrinsicId::LowestAlgebraic
                | IntrinsicId::SmallestAlgebraic
        )
    ) {
        out.push(lower_algebraic_probe_arg(orig_fn, expr, ctx));
        return;
    }

    if matches!(
        intr_kind,
        ResolvedIntrinsicKind::Core(IntrinsicId::Length | IntrinsicId::ByteLength)
    ) {
        if idx == 1 {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(expr.span()),
                format!("FUNCTION '{orig_fn}' has invalid modifier argument"),
            ));
            return;
        }
        lower_length_target_arg(intr_kind, orig_fn, expr, out, ctx);
        return;
    }

    if let Expr::Data(dref) = expr {
        if dref
            .subscripts
            .iter()
            .any(|s| matches!(s, SubscriptItem::AllWildcard(_)))
        {
            if !intrinsic_accepts_all_table(intr_kind) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(dref.span),
                    format!("FUNCTION '{orig_fn}' does not accept ALL table subscripts"),
                ));
                return;
            }
            if let Some(slice) = lower_all_table_slice(dref, intr_kind, orig_fn, ctx) {
                out.push(HirM12Arg::TableSlice(slice));
            }
            return;
        }
        if try_lower_raw_storage_or_alphabet_arg(dref, intr_kind, orig_fn, idx, out, ctx) {
            return;
        }
    }

    let (hir_e, cat) = lower_expr_with_cat(expr, ctx);
    validate_intrinsic_arg_category(intr_kind, orig_fn, idx, cat, expr.span(), ctx);
    out.push(HirM12Arg::Expr(hir_e));
}

/// Attempts to lower a plain [`DataRef`] argument as a [`HirM12Arg::RawStoragePlace`] or `CHAR`/`ORD` alphabet table.
///
/// # Arguments
///
/// * `dref` - Candidate AST [`DataRef`].
/// * `intr_kind` - Target intrinsic.
/// * `orig_fn` - Display name of the intrinsic.
/// * `idx` - 0-based argument position.
/// * `out` - Output [`HirM12Arg`] buffer.
/// * `ctx` - Active [`UnitLowerCtx`].
fn try_lower_raw_storage_or_alphabet_arg(
    dref: &DataRef,
    intr_kind: ResolvedIntrinsicKind,
    orig_fn: &str,
    idx: usize,
    out: &mut Vec<HirM12Arg>,
    ctx: &mut UnitLowerCtx<'_>,
) -> bool {
    if ((idx == 0)
        & matches!(
            intr_kind,
            ResolvedIntrinsicKind::Core(
                IntrinsicId::BitOf
                    | IntrinsicId::HexOf
                    | IntrinsicId::ContentOf
                    | IntrinsicId::DisplayOf
                    | IntrinsicId::NationalOf
                    | IntrinsicId::StoredCharLength
                    | IntrinsicId::Ulength
                    | IntrinsicId::Upos
                    | IntrinsicId::Usubstr
                    | IntrinsicId::Usupplementary
                    | IntrinsicId::Uvalid
                    | IntrinsicId::Uwidth
                    | IntrinsicId::Trim
                    | IntrinsicId::Convert
            ) | ResolvedIntrinsicKind::Ext(HirExtIntrinsic::ContentLength)
        ))
        && (dref.modifier == DataRefModifier::Plain) & lookup_constant_silent(dref, ctx).is_none()
        && let Some(pl) = resolve_place(dref, ctx)
    {
        let is_trim_or_conv = matches!(
            intr_kind,
            ResolvedIntrinsicKind::Core(IntrinsicId::Trim | IntrinsicId::Convert)
        );
        if !is_trim_or_conv | (pl.effective_ty.category() == DataCategory::National) {
            if matches!(
                intr_kind,
                ResolvedIntrinsicKind::Core(IntrinsicId::ContentOf)
                    | ResolvedIntrinsicKind::Ext(HirExtIntrinsic::ContentLength)
            ) & (pl.effective_ty.category() != DataCategory::Pointer)
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(dref.span),
                    format!("FUNCTION '{orig_fn}' requires a POINTER argument"),
                ));
            }
            out.push(HirM12Arg::RawStoragePlace(pl));
            return true;
        }
    }

    if idx == 1
        && matches!(
            intr_kind,
            ResolvedIntrinsicKind::Core(
                IntrinsicId::TestFormattedDatetime
                    | IntrinsicId::IntegerOfFormattedDate
                    | IntrinsicId::SecondsFromFormattedTime
            )
        )
        && dref.modifier == DataRefModifier::Plain
        && lookup_constant_silent(dref, ctx).is_none()
        && let Some(pl) = resolve_place(dref, ctx)
        && matches!(
            pl.effective_ty,
            HirType::Alphanumeric { .. }
                | HirType::Alphabetic { .. }
                | HirType::AlphanumericEdited { .. }
                | HirType::ZonedDecimal { .. }
                | HirType::NumericEdited { .. }
                | HirType::Group { .. }
        )
    {
        out.push(HirM12Arg::RawStoragePlace(pl));
        return true;
    }

    if ((idx == 1)
        & matches!(
            intr_kind,
            ResolvedIntrinsicKind::Core(IntrinsicId::Char | IntrinsicId::Ord)
        )
        & dref.name.qualifiers.is_empty()
        & dref.subscripts.is_empty()
        & dref.refmod.is_none())
        && let Some(alph) = ctx.alphabets.iter().find(|a| a.name == dref.name.base)
    {
        out.push(HirM12Arg::Expr(HirExpr::Const {
            value: HirConstValue::Bytes(alph.ranks.clone()),
            span: dref.span,
        }));
        return true;
    }

    false
}

/// Checks whether `expr` at `(intr_kind, idx)` is an intrinsic modifier keyword rather than a variable.
///
/// # Arguments
///
/// * `intr_kind` - Target intrinsic.
/// * `idx` - 0-based argument index.
/// * `expr` - Candidate AST expression.
/// * `ctx` - Active [`UnitLowerCtx`].
fn try_extract_intrinsic_keyword(
    intr_kind: ResolvedIntrinsicKind,
    idx: usize,
    expr: &Expr,
    ctx: &UnitLowerCtx<'_>,
) -> Option<SymbolId> {
    let Expr::Data(dref) = expr else {
        return None;
    };
    if (dref.modifier != DataRefModifier::Plain)
        | !dref.name.qualifiers.is_empty()
        | !dref.subscripts.is_empty()
        | dref.refmod.is_some()
    {
        return None;
    }
    let word = ctx.interner.resolve_canonical(dref.name.base).unwrap_or("");
    let matched = match (intr_kind, idx) {
        (ResolvedIntrinsicKind::Core(IntrinsicId::ModuleId), 0) => matches!(
            word,
            "CURRENT" | "NESTED" | "ACTIVATING" | "TOP-LEVEL" | "STACK"
        ),
        (ResolvedIntrinsicKind::Core(IntrinsicId::Trim), 1) => {
            matches!(word, "LEADING" | "TRAILING")
        }
        (ResolvedIntrinsicKind::Core(IntrinsicId::Substitute), i) if i >= 1 => {
            matches!(word, "ANYCASE" | "FIRST" | "LAST")
        }
        (ResolvedIntrinsicKind::Core(IntrinsicId::FormattedCurrentDate), 1)
        | (ResolvedIntrinsicKind::Core(IntrinsicId::FormattedTime), 2 | 3)
        | (ResolvedIntrinsicKind::Core(IntrinsicId::FormattedDatetime), 3 | 4) => {
            word == "SYSTEM-OFFSET"
        }
        (ResolvedIntrinsicKind::Core(IntrinsicId::Length | IntrinsicId::ByteLength), 1) => {
            matches!(word, "PHYSICAL" | "LOCALE")
        }
        (ResolvedIntrinsicKind::Core(IntrinsicId::FindString), i) if i >= 2 => {
            matches!(word, "ANYCASE" | "LAST" | "AFTER")
        }
        (ResolvedIntrinsicKind::Core(IntrinsicId::NumvalC | IntrinsicId::TestNumvalC), 1..) => {
            matches!(word, "ANYCASE" | "OMITTED")
        }
        (ResolvedIntrinsicKind::Core(IntrinsicId::Convert), i) if i >= 1 => matches!(
            word,
            "ANY"
                | "ANUM"
                | "ALPHANUMERIC"
                | "HEX"
                | "HEXADECIMAL"
                | "NAT"
                | "NATIONAL"
                | "BYTE"
                | "BIT"
                | "BASE64"
                | "UTF-8"
                | "UTF8"
                | "LOWER-CASE"
                | "UPPER-CASE"
        ),
        _ => word == "OMITTED",
    };
    matched.then_some(dref.name.base)
}

/// Lowers `HIGHEST-ALGEBRAIC` / `LOWEST-ALGEBRAIC` / `SMALLEST-ALGEBRAIC` target item probe.
///
/// # Arguments
///
/// * `orig_fn` - Display name of the intrinsic.
/// * `expr` - Target data-item AST expression.
/// * `ctx` - Active [`UnitLowerCtx`].
fn lower_algebraic_probe_arg(orig_fn: &str, expr: &Expr, ctx: &mut UnitLowerCtx<'_>) -> HirM12Arg {
    if let Expr::Data(dref) = expr
        && let Some(pl) = resolve_place(dref, ctx)
    {
        if let Some((digits, scale, signedness)) = extract_numeric_algebraic_spec(&pl.effective_ty)
        {
            return HirM12Arg::AlgebraicProbe(HirAlgebraicSpec {
                digits,
                scale,
                signedness,
            });
        }
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            format!("FUNCTION '{orig_fn}' requires a numeric or numeric-edited identifier"),
        ));
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(expr.span()),
            format!("FUNCTION '{orig_fn}' requires a numeric data-item identifier"),
        ));
    }
    HirM12Arg::AlgebraicProbe(HirAlgebraicSpec {
        digits: 1,
        scale: 0,
        signedness: Signedness::Unsigned,
    })
}

/// Extracts `(digits, scale, signedness)` for algebraic range intrinsics (using `digits = 0` + encoded `scale` for floats).
///
/// # Arguments
///
/// * `ty` - Target [`HirType`].
#[must_use]
fn extract_numeric_algebraic_spec(ty: &HirType) -> Option<(u16, i16, Signedness)> {
    match ty {
        HirType::ZonedDecimal {
            digits,
            scale,
            sign,
            ..
        } => {
            let signedness = match sign {
                NumericSignSpec::Unsigned => Signedness::Unsigned,
                _ => Signedness::Signed,
            };
            Some((u16::from(digits.get()), scale.get(), signedness))
        }
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            trunc: TruncationPolicy::FullBinaryRange,
            ..
        } if scale.get() == 0
            && matches!(
                (*byte_width, digits.get()),
                (1, 3) | (2, 5) | (4, 10) | (8, 20)
            ) =>
        {
            Some((0, 10 + i16::from(*byte_width), *sign))
        }
        HirType::PackedDecimal {
            digits,
            scale,
            sign,
            ..
        }
        | HirType::BinaryInt {
            digits,
            scale,
            sign,
            ..
        } => Some((u16::from(digits.get()), scale.get(), *sign)),
        HirType::NumericEdited {
            digits,
            scale,
            sign_capability,
            ..
        } => Some((u16::from(digits.get()), scale.get(), *sign_capability)),
        HirType::FloatBinary { width } => {
            let code = match width {
                FloatBinaryWidth::Bits32 => 1,
                FloatBinaryWidth::Bits64 => 2,
                FloatBinaryWidth::Bits128 => 3,
            };
            Some((0, code, Signedness::Signed))
        }
        HirType::FloatDecimal { width } => {
            let digs = match width {
                FloatDecimalWidth::Decimal64 => 16,
                FloatDecimalWidth::Decimal128 => 34,
            };
            Some((digs, 0, Signedness::Signed))
        }
        _ => None,
    }
}

/// Lowers `FUNCTION LENGTH(x)` / `FUNCTION BYTE-LENGTH(x)` (including `ODO` variable-length groups).
///
/// # Arguments
///
/// * `intr_kind` - `Length` vs `ByteLength`.
/// * `orig_fn` - Display name of the intrinsic.
/// * `expr` - Measured argument AST expression.
/// * `out` - Output [`HirM12Arg`] list.
/// * `ctx` - Active [`UnitLowerCtx`].
fn lower_length_target_arg(
    intr_kind: ResolvedIntrinsicKind,
    orig_fn: &str,
    expr: &Expr,
    out: &mut Vec<HirM12Arg>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if let Expr::Literal { atom, span } = expr
        && matches!(
            atom,
            ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_)
        )
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(*span),
            format!("FUNCTION '{orig_fn}' argument may not be a numeric literal"),
        ));
        out.push(HirM12Arg::Expr(HirExpr::Const {
            value: HirConstValue::Bytes(vec![b' ']),
            span: *span,
        }));
        return;
    }

    if let Expr::Data(dref) = expr
        && ((dref.modifier == DataRefModifier::Plain) & lookup_constant_silent(dref, ctx).is_none())
    {
        if (!dref.subscripts.is_empty() & dref.refmod.is_none())
            && let Some((item_id, item)) = ctx
                .symtab
                .resolve_symbol(
                    ctx.scope,
                    dref.name.base,
                    &dref.name.qualifiers,
                    dref.name.span,
                    ctx.interner,
                    ctx.sink,
                )
                .and_then(|r| match r {
                    ResolvedSymbol::DataItem(id) => ctx
                        .layout
                        .items
                        .get(id.as_u32() as usize)
                        .cloned()
                        .map(|it| (id, it)),
                    _ => None,
                })
            && dref.subscripts.len() < item.dimensions.len()
        {
            for sub in &dref.subscripts {
                if let SubscriptItem::Expr(se) = sub {
                    let _ignored = lower_expr_with_cat(se, ctx);
                }
            }
            out.push(HirM12Arg::RawStoragePlace(HirPlace {
                item: item_id,
                static_offset: item.byte_offset,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: item.ty,
                check_mask: ExceptionCheckMask::NONE,
                span: dref.span,
            }));
            return;
        }
        if let Some(pl) = crate::lower_hir::resolve_place_allow_table(dref, ctx) {
            let is_char_len = matches!(intr_kind, ResolvedIntrinsicKind::Core(IntrinsicId::Length));
            if (dref.refmod.is_none() & dref.subscripts.is_empty())
                && let Some(odo_probe) =
                    try_build_odo_group_length_probe(pl.item, is_char_len, dref.span, ctx)
            {
                out.push(odo_probe);
                return;
            }
            out.push(HirM12Arg::RawStoragePlace(pl));
            return;
        }
    }

    let (hir_e, _) = lower_expr_with_cat(expr, ctx);
    out.push(HirM12Arg::Expr(hir_e));
}

/// Builds IBM table-element [`HirM12Arg::OdoLengthProbe`] when `grp` carries its own dimension.
///
/// # Arguments
///
/// * `item_id` - Target [`coblang_common::DataItemId`].
/// * `grp` - Solved [`HirDataItem`] entry.
/// * `char_units` - `true` for `FUNCTION LENGTH`, `false` for `FUNCTION BYTE-LENGTH`.
/// * `span` - Call site span.
/// * `ctx` - Active [`UnitLowerCtx`].
fn try_build_ibm_odo_length_probe(
    item_id: coblang_common::DataItemId,
    grp: &HirDataItem,
    char_units: bool,
    span: SourceSpan,
    ctx: &UnitLowerCtx<'_>,
) -> Option<HirM12Arg> {
    let parent_dims = grp
        .parent
        .and_then(|pid| ctx.layout.items.get(pid.as_u32() as usize))
        .map_or(0, |p| p.dimensions.len());
    let own_dim = grp.dimensions.get(parent_dims..).and_then(<[_]>::last)?;
    let mut stride = own_dim.element_byte_stride;
    if char_units && matches!(grp.ty.category(), DataCategory::National) {
        stride /= 2;
    }
    if let Some(probe) = own_dim
        .depending_on
        .and_then(|dep_id| {
            ctx.layout
                .items
                .get(dep_id.as_u32() as usize)
                .map(|dep_item| (dep_id, dep_item))
        })
        .map(|(dep_id, dep_item)| HirM12Arg::OdoLengthProbe {
            base_bytes: 0,
            odo_place: HirPlace {
                item: dep_id,
                static_offset: dep_item.byte_offset,
                subscripts: Vec::new(),
                refmod: None,
                effective_ty: dep_item.ty.clone(),
                check_mask: ExceptionCheckMask::NONE,
                span,
            },
            elem_stride: stride,
        })
    {
        return Some(probe);
    }
    let dummy_place = HirPlace {
        item: item_id,
        static_offset: grp.byte_offset,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: grp.ty.clone(),
        check_mask: ExceptionCheckMask::NONE,
        span,
    };
    Some(HirM12Arg::OdoLengthProbe {
        base_bytes: stride.saturating_mul(own_dim.max),
        odo_place: dummy_place,
        elem_stride: 0,
    })
}

/// Builds [`HirM12Arg::OdoLengthProbe`] when `item_id` is a group containing a subordinate `OCCURS DEPENDING ON` table.
///
/// # Arguments
///
/// * `item_id` - Group [`coblang_common::DataItemId`].
/// * `char_units` - `true` for `FUNCTION LENGTH`, `false` for `FUNCTION BYTE-LENGTH`.
/// * `span` - Call site span.
/// * `ctx` - Active [`UnitLowerCtx`].
fn try_build_odo_group_length_probe(
    item_id: coblang_common::DataItemId,
    char_units: bool,
    span: SourceSpan,
    ctx: &UnitLowerCtx<'_>,
) -> Option<HirM12Arg> {
    ctx.layout
        .items
        .get(item_id.as_u32() as usize)
        .and_then(|grp| {
            if ctx.dialect.base_dialect == coblang_common::Dialect::Ibm
                && let Some(ibm_probe) =
                    try_build_ibm_odo_length_probe(item_id, grp, char_units, span, ctx)
            {
                return Some(ibm_probe);
            }
            if grp.children.is_empty() {
                return None;
            }
            let has_nat_odo_child = char_units
                && grp.children.iter().any(|&cid| {
                    ctx.layout
                        .items
                        .get(cid.as_u32() as usize)
                        .is_some_and(|ch| {
                            matches!(ch.ty.category(), DataCategory::National)
                                && ch
                                    .dimensions
                                    .first()
                                    .is_some_and(|d| d.depending_on.is_some())
                        })
                });
            if !has_nat_odo_child {
                return matches!(
                    grp.ty,
                    HirType::Group {
                        odo_presence: DynamicOdoPresence::HasDynamicOdo,
                        ..
                    }
                )
                .then(|| {
                    HirM12Arg::Expr(HirExpr::LengthOf(HirPlace {
                        item: item_id,
                        static_offset: grp.byte_offset,
                        subscripts: Vec::new(),
                        refmod: None,
                        effective_ty: grp.ty.clone(),
                        check_mask: ExceptionCheckMask::NONE,
                        span,
                    }))
                });
            }
            grp.children.iter().find_map(|&cid| {
                ctx.layout
                    .items
                    .get(cid.as_u32() as usize)
                    .and_then(|child| {
                        let first_dim = child.dimensions.first()?;
                        let dep_id = first_dim.depending_on?;
                        ctx.layout
                            .items
                            .get(dep_id.as_u32() as usize)
                            .map(|dep_item| {
                                let prefix_bytes = child
                                    .byte_offset
                                    .as_u32()
                                    .saturating_sub(grp.byte_offset.as_u32());
                                let mut stride = first_dim.element_byte_stride;
                                let mut base = prefix_bytes;
                                if matches!(child.ty.category(), DataCategory::National) {
                                    stride /= 2;
                                    base /= 2;
                                }
                                let odo_place = HirPlace {
                                    item: dep_id,
                                    static_offset: dep_item.byte_offset,
                                    subscripts: Vec::new(),
                                    refmod: None,
                                    effective_ty: dep_item.ty.clone(),
                                    check_mask: ExceptionCheckMask::NONE,
                                    span,
                                };
                                HirM12Arg::OdoLengthProbe {
                                    base_bytes: base,
                                    odo_place,
                                    elem_stride: stride,
                                }
                            })
                    })
            })
        })
}

/// Returns `true` if `intr_kind` accepts `ALL` table-slice arguments per ISO 2023.
///
/// # Arguments
///
/// * `intr_kind` - Target intrinsic.
#[must_use]
const fn intrinsic_accepts_all_table(intr_kind: ResolvedIntrinsicKind) -> bool {
    matches!(
        intr_kind,
        ResolvedIntrinsicKind::Core(
            IntrinsicId::Max
                | IntrinsicId::Min
                | IntrinsicId::OrdMax
                | IntrinsicId::OrdMin
                | IntrinsicId::Sum
                | IntrinsicId::Mean
                | IntrinsicId::Median
                | IntrinsicId::Midrange
                | IntrinsicId::Range
                | IntrinsicId::Variance
                | IntrinsicId::StandardDeviation
                | IntrinsicId::PresentValue
        )
    )
}

/// Lowers an `ALL`-subscripted `DataRef` (`TAB(ALL)`, `TAB(1, ALL)`, `TAB(ALL, ALL)`) into a [`HirTableSlice`].
///
/// # Arguments
///
/// * `dref` - Table element `DataRef` containing one or more `SubscriptItem::AllWildcard` items.
/// * `intr_kind` - Enclosing intrinsic kind.
/// * `orig_fn` - Display name of the intrinsic.
/// * `ctx` - Active [`UnitLowerCtx`].
fn lower_all_table_slice(
    dref: &DataRef,
    intr_kind: ResolvedIntrinsicKind,
    orig_fn: &str,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirTableSlice> {
    let resolved = ctx.symtab.resolve_symbol(
        ctx.scope,
        dref.name.base,
        &dref.name.qualifiers,
        dref.name.span,
        ctx.interner,
        ctx.sink,
    )?;
    let ResolvedSymbol::DataItem(item_id) = resolved else {
        return None;
    };
    ctx.layout
        .items
        .get(item_id.as_u32() as usize)
        .cloned()
        .and_then(|item| {
            lower_resolved_all_table_slice(dref, item_id, &item, intr_kind, orig_fn, ctx)
        })
}

/// Builds a [`HirTableSlice`] from a resolved table [`HirDataItem`].
///
/// # Arguments
///
/// * `dref` - Table element `DataRef` containing `ALL` subscripts.
/// * `item_id` - Resolved table [`coblang_common::DataItemId`].
/// * `item` - Cloned table [`HirDataItem`] layout record.
/// * `intr_kind` - Enclosing intrinsic kind.
/// * `orig_fn` - Display name of the intrinsic.
/// * `ctx` - Active [`UnitLowerCtx`].
fn lower_resolved_all_table_slice(
    dref: &DataRef,
    item_id: coblang_common::DataItemId,
    item: &HirDataItem,
    intr_kind: ResolvedIntrinsicKind,
    orig_fn: &str,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirTableSlice> {
    if item.dimensions.len() != dref.subscripts.len() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(dref.span),
            format!(
                "table expects {} subscript(s), found {}",
                item.dimensions.len(),
                dref.subscripts.len()
            ),
        ));
        return None;
    }

    let mut fixed_subs = Vec::new();
    let mut varying_dims = Vec::new();
    for (sub_item, dim) in dref.subscripts.iter().zip(item.dimensions.iter()) {
        match sub_item {
            SubscriptItem::Expr(e) => {
                let sub_e = lower_expr_with_cat(e, ctx).0;
                fixed_subs.push((sub_e, dim.element_byte_stride));
            }
            SubscriptItem::AllWildcard(_) => {
                let bound = dim
                    .depending_on
                    .and_then(|dep_id| {
                        ctx.layout
                            .items
                            .get(dep_id.as_u32() as usize)
                            .map(|dep_item| (dep_id, dep_item))
                    })
                    .map_or(HirSliceBound::StaticCount(dim.max), |(dep_id, dep_item)| {
                        HirSliceBound::DynamicOdo {
                            dep_place: HirPlace {
                                item: dep_id,
                                static_offset: dep_item.byte_offset,
                                subscripts: Vec::new(),
                                refmod: None,
                                effective_ty: dep_item.ty.clone(),
                                check_mask: ExceptionCheckMask::NONE,
                                span: dref.span,
                            },
                            max_occurs: dim.max,
                        }
                    });
                varying_dims.push((bound, dim.element_byte_stride));
            }
        }
    }

    let mut effective_ty = item.ty.clone();
    let hir_refmod = dref.refmod.as_ref().map(|rm| {
        let off = Box::new(lower_expr_with_cat(&rm.offset, ctx).0);
        let len = rm
            .length
            .as_ref()
            .map(|l| Box::new(lower_expr_with_cat(l, ctx).0));
        effective_ty = HirType::Alphanumeric {
            byte_len: item
                .ty
                .static_byte_size_for_target(ctx.dialect.pointer_width),
            justified: JustifiedSpec::Left,
        };
        HirRefMod {
            offset: off,
            length: len,
        }
    });

    validate_intrinsic_arg_category(
        intr_kind,
        orig_fn,
        0,
        effective_ty.category(),
        dref.span,
        ctx,
    );

    Some(HirTableSlice {
        base_place: HirPlace {
            item: item_id,
            static_offset: item.byte_offset,
            subscripts: fixed_subs,
            refmod: hir_refmod,
            effective_ty,
            check_mask: ExceptionCheckMask::NONE,
            span: dref.span,
        },
        varying_dims,
    })
}

/// Validates positional argument category compatibility for `intr_kind` (`0012_intrinsic_functions_argument_type`).
///
/// # Arguments
///
/// * `intr_kind` - Target intrinsic.
/// * `orig_fn` - Display name of the intrinsic.
/// * `idx` - 0-based argument index.
/// * `cat` - Actual [`DataCategory`] of the argument.
/// * `span` - Argument [`SourceSpan`].
/// * `ctx` - Active [`UnitLowerCtx`].
fn validate_intrinsic_arg_category(
    intr_kind: ResolvedIntrinsicKind,
    orig_fn: &str,
    idx: usize,
    cat: DataCategory,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let requires_numeric = match intr_kind {
        ResolvedIntrinsicKind::Core(
            IntrinsicId::Abs
            | IntrinsicId::Acos
            | IntrinsicId::Asin
            | IntrinsicId::Atan
            | IntrinsicId::Cos
            | IntrinsicId::Exp
            | IntrinsicId::Exp10
            | IntrinsicId::Factorial
            | IntrinsicId::FractionPart
            | IntrinsicId::Integer
            | IntrinsicId::IntegerPart
            | IntrinsicId::Log
            | IntrinsicId::Log10
            | IntrinsicId::Mod
            | IntrinsicId::Rem
            | IntrinsicId::Sign
            | IntrinsicId::Sin
            | IntrinsicId::Sqrt
            | IntrinsicId::Tan
            | IntrinsicId::Annuity
            | IntrinsicId::PresentValue
            | IntrinsicId::Sum
            | IntrinsicId::Mean
            | IntrinsicId::Median
            | IntrinsicId::Midrange
            | IntrinsicId::Range
            | IntrinsicId::Variance
            | IntrinsicId::StandardDeviation
            | IntrinsicId::Random
            | IntrinsicId::IntegerOfDate
            | IntrinsicId::DateOfInteger
            | IntrinsicId::IntegerOfDay
            | IntrinsicId::DayOfInteger
            | IntrinsicId::DateToYyyymmdd
            | IntrinsicId::DayToYyyyddd
            | IntrinsicId::YearToYyyy
            | IntrinsicId::CombinedDatetime
            | IntrinsicId::TestDateYyyymmdd
            | IntrinsicId::TestDayYyyyddd
            | IntrinsicId::CharNational
            | IntrinsicId::BooleanOfInteger,
        ) => true,
        ResolvedIntrinsicKind::Core(IntrinsicId::Char | IntrinsicId::LocaleTimeFromSeconds) => {
            idx == 0
        }
        ResolvedIntrinsicKind::Core(IntrinsicId::FormattedDate) => idx == 1,
        ResolvedIntrinsicKind::Core(
            IntrinsicId::FormattedTime | IntrinsicId::FormattedDatetime | IntrinsicId::BaseConvert,
        ) => idx >= 1,
        _ => false,
    };

    let allow_group_date = matches!(
        (ctx.dialect.base_dialect, idx, cat, intr_kind),
        (
            coblang_common::Dialect::Cobol2023,
            0,
            DataCategory::Alphanumeric | DataCategory::Group,
            ResolvedIntrinsicKind::Core(
                IntrinsicId::DateToYyyymmdd
                    | IntrinsicId::DayToYyyyddd
                    | IntrinsicId::YearToYyyy
                    | IntrinsicId::TestDateYyyymmdd
                    | IntrinsicId::TestDayYyyyddd
            )
        )
    );

    if requires_numeric
        && !allow_group_date
        && !matches!(cat, DataCategory::Numeric | DataCategory::Index)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("FUNCTION '{orig_fn}' has invalid non-numeric argument"),
        ));
    }
}

/// Validates ISO 8601 date/time format arguments on `FORMATTED-*`, `INTEGER-OF-FORMATTED-DATE`,
/// `SECONDS-FROM-FORMATTED-TIME`, and `TEST-FORMATTED-DATETIME` (`syn_functions/0013`, `0014`, `run_functions/0119`).
///
/// # Arguments
///
/// * `intr_kind` - Target intrinsic.
/// * `orig_fn` - Display name of the intrinsic.
/// * `raw_args` - Raw AST arguments.
/// * `span` - Call span.
/// * `ctx` - Active [`UnitLowerCtx`].
fn validate_formatted_datetime_args(
    intr_kind: ResolvedIntrinsicKind,
    orig_fn: &str,
    raw_args: &[SubscriptItem],
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let ResolvedIntrinsicKind::Core(id) = intr_kind else {
        return;
    };
    if !matches!(
        id,
        IntrinsicId::FormattedCurrentDate
            | IntrinsicId::FormattedDate
            | IntrinsicId::FormattedTime
            | IntrinsicId::FormattedDatetime
            | IntrinsicId::IntegerOfFormattedDate
            | IntrinsicId::SecondsFromFormattedTime
            | IntrinsicId::TestFormattedDatetime
    ) {
        return;
    }
    let Some(SubscriptItem::Expr(fmt_expr)) = raw_args.first() else {
        return;
    };
    let Some(fmt_str) = extract_compile_time_string(fmt_expr, ctx) else {
        let is_undef_data = matches!(
            fmt_expr,
            Expr::Data(dref)
                if ctx
                    .symtab
                    .resolve_symbol_silent(ctx.scope, dref.name.base, &dref.name.qualifiers)
                    .is_none()
        );
        let cat = lower_expr_with_cat(fmt_expr, ctx).1;
        let is_valid_str_var = is_undef_data
            || matches!(
                cat,
                DataCategory::Alphanumeric
                    | DataCategory::Alphabetic
                    | DataCategory::AlphanumericEdited
                    | DataCategory::Group
                    | DataCategory::National
            );
        if !is_valid_str_var {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(fmt_expr.span()),
                format!("FUNCTION '{orig_fn}' has invalid date/time format argument"),
            ));
            return;
        }
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::CallParams,
            Some(span),
            format!("FUNCTION '{orig_fn}' has format in variable"),
        ));
        return;
    };

    let wrong_dp = match ctx.decimal_point {
        DecimalPointKind::Period => fmt_str.contains(','),
        DecimalPointKind::Comma => fmt_str.contains('.'),
    };
    if wrong_dp || !is_valid_compile_time_datetime_format(id, &fmt_str, raw_args, ctx.interner) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("FUNCTION '{orig_fn}' has invalid date/time format"),
        ));
    }
}

/// Checks whether compile-time ISO 8601 format string `fmt_str` is accepted by date/time intrinsic `id`.
///
/// # Arguments
///
/// * `id` - Date/time [`IntrinsicId`].
/// * `fmt_str` - Compile-time format string literal.
/// * `raw_args` - Raw AST arguments (inspected for `SYSTEM-OFFSET` / explicit offset arguments).
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
fn is_valid_compile_time_datetime_format(
    id: IntrinsicId,
    fmt_str: &str,
    raw_args: &[SubscriptItem],
    interner: &SymbolInterner,
) -> bool {
    let zero = coblang_decimal::FixedDecimal::ZERO;
    match id {
        IntrinsicId::FormattedDate => dt_formatted_date(fmt_str, 1).is_ok(),
        IntrinsicId::IntegerOfFormattedDate => {
            dt_formatted_date(fmt_str, 1).is_ok()
                | dt_formatted_datetime(fmt_str, 1, &zero, None, None).is_ok()
                | dt_formatted_datetime(fmt_str, 1, &zero, Some(0), None).is_ok()
        }
        IntrinsicId::FormattedCurrentDate => {
            fmt_str.contains('T')
                & dt_formatted_current_date(fmt_str, ClockSnapshot::from_unix_utc(0, 0), None)
                    .is_ok()
        }
        IntrinsicId::FormattedTime => {
            let has_sys_off = raw_args.iter().skip(2).any(|s| {
                matches!(s, SubscriptItem::Expr(e) if is_keyword_word_expr(e, "SYSTEM-OFFSET", interner))
            });
            if has_sys_off {
                dt_formatted_time(fmt_str, &zero, None, Some(0)).is_ok()
                    | dt_formatted_time(fmt_str, &zero, Some(0), None).is_ok()
            } else if raw_args.len() >= 3 {
                dt_formatted_time(fmt_str, &zero, Some(0), None).is_ok()
            } else {
                dt_formatted_time(fmt_str, &zero, None, None).is_ok()
                    | dt_formatted_time(fmt_str, &zero, Some(0), None).is_ok()
            }
        }
        IntrinsicId::SecondsFromFormattedTime => {
            dt_formatted_time(fmt_str, &zero, None, None).is_ok()
                | dt_formatted_time(fmt_str, &zero, Some(0), None).is_ok()
                | dt_formatted_datetime(fmt_str, 1, &zero, None, None).is_ok()
                | dt_formatted_datetime(fmt_str, 1, &zero, Some(0), None).is_ok()
        }
        IntrinsicId::FormattedDatetime => {
            let has_sys_off = raw_args.iter().skip(3).any(|s| {
                matches!(s, SubscriptItem::Expr(e) if is_keyword_word_expr(e, "SYSTEM-OFFSET", interner))
            });
            if has_sys_off {
                dt_formatted_datetime(fmt_str, 1, &zero, None, Some(0)).is_ok()
                    | dt_formatted_datetime(fmt_str, 1, &zero, Some(0), None).is_ok()
            } else if raw_args.len() >= 4 {
                dt_formatted_datetime(fmt_str, 1, &zero, Some(0), None).is_ok()
            } else {
                dt_formatted_datetime(fmt_str, 1, &zero, None, None).is_ok()
                    | dt_formatted_datetime(fmt_str, 1, &zero, Some(0), None).is_ok()
            }
        }
        _ => {
            dt_formatted_date(fmt_str, 1).is_ok()
                | dt_formatted_time(fmt_str, &zero, None, None).is_ok()
                | dt_formatted_time(fmt_str, &zero, Some(0), None).is_ok()
                | dt_formatted_datetime(fmt_str, 1, &zero, None, None).is_ok()
                | dt_formatted_datetime(fmt_str, 1, &zero, Some(0), None).is_ok()
        }
    }
}

/// Extracts a compile-time string literal or `01 CONSTANT` string from `expr`.
///
/// # Arguments
///
/// * `expr` - Candidate AST expression.
/// * `ctx` - Active [`UnitLowerCtx`].
#[must_use]
fn extract_compile_time_string(expr: &Expr, ctx: &UnitLowerCtx<'_>) -> Option<String> {
    match expr {
        Expr::Literal {
            atom: ValueAtom::String { bytes, .. },
            ..
        } => String::from_utf8(bytes.clone()).ok(),
        Expr::Data(dref) => match lookup_constant_silent(dref, ctx)? {
            ResolvedSymbol::Constant(HirConstValue::Bytes(b)) => String::from_utf8(b).ok(),
            _ => None,
        },
        _ => None,
    }
}

/// Computes `(return_ty, return_cat, static_char_len_opt, allows_refmod)` for `intr_kind`.
///
/// # Arguments
///
/// * `intr_kind` - Resolved intrinsic kind.
/// * `args` - Lowered [`HirM12Arg`] slice.
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
fn compute_intrinsic_return_type(
    intr_kind: ResolvedIntrinsicKind,
    args: &[HirM12Arg],
    interner: &SymbolInterner,
) -> (HirType, DataCategory, Option<u32>, bool) {
    let int_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let dec_ty = HirType::PackedDecimal {
        digits: DigitCount::try_new(36).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::try_new(18).unwrap_or(ScaleFactor::ZERO),
        sign: Signedness::Signed,
        unsigned_comp6: Comp6Mode::StandardComp3,
    };

    if intr_kind == ResolvedIntrinsicKind::Core(IntrinsicId::Abs)
        && let Some(HirM12Arg::Expr(HirExpr::Place(pl))) = args.first()
        && let Some((d, s, _)) = extract_numeric_algebraic_spec(&pl.effective_ty)
        && (1..=38).contains(&d)
    {
        let abs_ty = HirType::ZonedDecimal {
            digits: DigitCount::try_new(u8::try_from(d).unwrap_or(36)).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::try_new(s).unwrap_or(ScaleFactor::ZERO),
            sign: NumericSignSpec::EmbeddedTrailing,
            blank_zero: BlankZeroSpec::RetainZero,
        };
        return (abs_ty, DataCategory::Numeric, None, false);
    }

    match intr_kind {
        ResolvedIntrinsicKind::Ext(HirExtIntrinsic::ContentLength) => {
            (int_ty, DataCategory::Numeric, None, false)
        }
        ResolvedIntrinsicKind::Ext(_) => (
            HirType::Alphanumeric {
                byte_len: 1,
                justified: JustifiedSpec::Left,
            },
            DataCategory::Alphanumeric,
            Some(1),
            false,
        ),
        ResolvedIntrinsicKind::Core(IntrinsicId::Max | IntrinsicId::Min) => {
            let first_cat = first_series_arg_category(args);
            if matches!(
                first_cat,
                DataCategory::Alphanumeric | DataCategory::Alphabetic | DataCategory::National
            ) {
                let cat = if first_cat == DataCategory::National {
                    DataCategory::National
                } else {
                    DataCategory::Alphanumeric
                };
                (
                    HirType::Alphanumeric {
                        byte_len: 256,
                        justified: JustifiedSpec::Left,
                    },
                    cat,
                    None,
                    true,
                )
            } else {
                (dec_ty, DataCategory::Numeric, None, false)
            }
        }
        ResolvedIntrinsicKind::Core(id) => match id.return_kind() {
            IntrinsicReturnKind::Integer => (int_ty, DataCategory::Numeric, None, false),
            IntrinsicReturnKind::Numeric => (dec_ty, DataCategory::Numeric, None, false),
            IntrinsicReturnKind::National => {
                let allows_rm = id != IntrinsicId::CharNational;
                (
                    HirType::National {
                        char_len: 128,
                        justified: JustifiedSpec::Left,
                    },
                    DataCategory::National,
                    (id == IntrinsicId::CharNational).then_some(1),
                    allows_rm,
                )
            }
            IntrinsicReturnKind::Alphanumeric => {
                compute_alphanumeric_intrinsic_return(id, args, interner)
            }
        },
    }
}

/// Computes `(return_ty, return_cat, static_char_len_opt, allows_refmod)` for an [`IntrinsicReturnKind::Alphanumeric`] intrinsic.
///
/// # Arguments
///
/// * `id` - Core [`IntrinsicId`].
/// * `args` - Lowered [`HirM12Arg`] slice.
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
fn compute_alphanumeric_intrinsic_return(
    id: IntrinsicId,
    args: &[HirM12Arg],
    interner: &SymbolInterner,
) -> (HirType, DataCategory, Option<u32>, bool) {
    let is_nat_trim = (id == IntrinsicId::Trim)
        & matches!(
            args.first(),
            Some(HirM12Arg::RawStoragePlace(pl))
                if pl.effective_ty.category() == DataCategory::National
        );
    let is_nat_convert = (id == IntrinsicId::Convert)
        & args.last().is_some_and(|a| {
            matches!(
                a,
                HirM12Arg::Keyword(s)
                    if matches!(interner.resolve_canonical(*s), Ok("NAT" | "NATIONAL"))
            )
        });
    if is_nat_trim | is_nat_convert {
        return (
            HirType::National {
                char_len: 128,
                justified: JustifiedSpec::Left,
            },
            DataCategory::National,
            None,
            true,
        );
    }
    let static_len = match id {
        IntrinsicId::Char => Some(1),
        IntrinsicId::CurrentDate | IntrinsicId::WhenCompiled => Some(21),
        IntrinsicId::ModuleDate => Some(8),
        IntrinsicId::ModuleTime => Some(6),
        IntrinsicId::Uuid4 => Some(36),
        IntrinsicId::ExceptionStatus => Some(31),
        _ => None,
    };
    let allows_rm = id != IntrinsicId::Char;
    let byte_len = static_len.unwrap_or(256);
    (
        HirType::Alphanumeric {
            byte_len,
            justified: JustifiedSpec::Left,
        },
        DataCategory::Alphanumeric,
        static_len,
        allows_rm,
    )
}

/// Determines the [`DataCategory`] of the first argument of `MAX` / `MIN`.
///
/// # Arguments
///
/// * `args` - Lowered [`HirM12Arg`] slice.
#[must_use]
const fn first_series_arg_category(args: &[HirM12Arg]) -> DataCategory {
    match args.first() {
        Some(HirM12Arg::TableSlice(ts)) => ts.base_place.effective_ty.category(),
        Some(HirM12Arg::Expr(HirExpr::Place(pl))) => pl.effective_ty.category(),
        Some(HirM12Arg::Expr(HirExpr::Const { value, .. })) => match value {
            HirConstValue::Decimal { .. }
            | HirConstValue::Float(_)
            | HirConstValue::Figurative(HirFigurative::Zero) => DataCategory::Numeric,
            HirConstValue::NationalBytes(_) => DataCategory::National,
            _ => DataCategory::Alphanumeric,
        },
        _ => DataCategory::Numeric,
    }
}

/// Validates reference modification on a function result (`0011_intrinsic_functions_reference_modification`)
/// and lowers `refmod` into `Option<HirRefMod>`.
///
/// # Arguments
///
/// * `orig_fn` - Display name of the function.
/// * `refmod` - Optional AST [`RefModSpec`].
/// * `allows_refmod` - Whether the callee's return category allows reference modification.
/// * `static_max_len` - Known compile-time result length if fixed (`Some(21)` for `CURRENT-DATE`, etc.).
/// * `return_ty` - Mutable result [`HirType`].
/// * `return_cat` - Mutable result [`DataCategory`].
/// * `ctx` - Active [`UnitLowerCtx`].
fn validate_and_lower_fn_refmod(
    orig_fn: &str,
    refmod: Option<&RefModSpec>,
    allows_refmod: bool,
    static_max_len: Option<u32>,
    return_ty: &mut HirType,
    return_cat: DataCategory,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirRefMod> {
    let rm = refmod?;
    if !allows_refmod
        | !matches!(
            return_cat,
            DataCategory::Alphanumeric | DataCategory::Alphabetic | DataCategory::National
        )
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(rm.span),
            format!("FUNCTION '{orig_fn}' may not be reference modified"),
        ));
        return None;
    }

    let static_off = crate::typecheck::extract_static_int(&rm.offset, ctx.interner);
    let static_len = rm
        .length
        .as_deref()
        .and_then(|l| crate::typecheck::extract_static_int(l, ctx.interner));

    if let Some(off) = static_off {
        if off < 1 {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(rm.span),
                format!("reference modification offset ({off}) must be >= 1"),
            ));
        } else if let Some(max_c) = static_max_len
            && off > i128::from(max_c)
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(rm.span),
                format!(
                    "reference modification offset ({off}) exceeds length ({max_c}) of FUNCTION '{orig_fn}'"
                ),
            ));
        }
    }
    if let Some(len) = static_len {
        if len < 1 {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(rm.span),
                format!("reference modification length ({len}) must be >= 1"),
            ));
        } else if let (Some(off), Some(max_c)) = (static_off, static_max_len)
            && (off >= 1) & (off.saturating_add(len).saturating_sub(1) > i128::from(max_c))
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(rm.span),
                format!(
                    "reference modification range ({off}:{len}) exceeds length ({max_c}) of FUNCTION '{orig_fn}'"
                ),
            ));
        }
    }

    let off_hir = Box::new(lower_expr_with_cat(&rm.offset, ctx).0);
    let len_hir = rm
        .length
        .as_ref()
        .map(|l| Box::new(lower_expr_with_cat(l, ctx).0));

    if let Some(len_i) = static_len
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&n| n >= 1)
    {
        *return_ty = if return_cat == DataCategory::National {
            HirType::National {
                char_len: len_i,
                justified: JustifiedSpec::Left,
            }
        } else {
            HirType::Alphanumeric {
                byte_len: len_i,
                justified: JustifiedSpec::Left,
            }
        };
    }

    Some(HirRefMod {
        offset: off_hir,
        length: len_hir,
    })
}

/// Checks whether `expr` is a bare single-word `DataRef` matching canonical uppercase `kw`.
///
/// # Arguments
///
/// * `expr` - Candidate AST expression.
/// * `kw` - Expected canonical uppercase keyword.
/// * `interner` - Shared [`SymbolInterner`].
#[must_use]
fn is_keyword_word_expr(expr: &Expr, kw: &str, interner: &SymbolInterner) -> bool {
    let Expr::Data(dref) = expr else {
        return false;
    };
    (dref.modifier == DataRefModifier::Plain)
        & dref.name.qualifiers.is_empty()
        & dref.subscripts.is_empty()
        & dref.refmod.is_none()
        & (interner.resolve_canonical(dref.name.base).unwrap_or("") == kw)
}

/// Produces a harmless fallback numeric `0` expression after emitting a function diagnostic.
///
/// # Arguments
///
/// * `span` - Source span of the invalid function call.
#[must_use]
const fn dummy_fn_result(span: SourceSpan) -> (HirExpr, DataCategory) {
    (
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span,
        },
        DataCategory::Numeric,
    )
}
