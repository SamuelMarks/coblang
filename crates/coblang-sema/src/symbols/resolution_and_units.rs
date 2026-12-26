//! Cohesive `resolution_and_units` submodule for `symbols`.

use super::{
    C_KEYWORDS, DebugSubfieldSpec, LabelValidationCtx, ProgramDefValidationPolicy,
    ProgramEntryRole, ResolvedSymbol, ReturningHeaderClause, ReturningSectionPolicy, SymbolTable,
};
use coblang_common::{Dialect, DigitCount, ScaleFactor, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    BlankZeroSpec, HirConstValue, HirDataItem, HirFigurative, HirType, JustifiedSpec,
    NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    CommonVisibility, CompilationGroup, CompilationUnit, FunctionUnit, ProcedureDivision,
    ProgramUnit, PrototypeKind,
};
use std::collections::{BTreeMap, BTreeSet};

/// Returns `true` when `ident` matches an exact lowercase ISO C keyword.
///
/// # Arguments
///
/// * `ident` - Candidate identifier or file stem.
#[must_use]
pub fn is_c_keyword(ident: &str) -> bool {
    C_KEYWORDS.binary_search(&ident).is_ok()
}

/// Validates that a COBOL source file's stem does not collide with a C keyword (`syn_definition/0001`).
///
/// # Arguments
///
/// * `file_stem` - Source file stem without extension (e.g. `"short"` from `"short.cob"`).
/// * `sink` - Diagnostic sink.
pub fn validate_source_basename_c_keyword(file_stem: &str, sink: &mut DiagnosticSink) {
    if is_c_keyword(file_stem) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            None,
            format!("invalid file base name '{file_stem}' - name duplicates a 'C' keyword"),
        ));
    }
}

/// Validates a `PROGRAM-ID` name against C-keyword, separator, quote, leading/trailing hyphen, and 31-byte rules (`syn_definition/0002`).
///
/// # Arguments
///
/// * `raw_name` - Original `PROGRAM-ID` spelling from source.
/// * `span` - `PROGRAM-ID` clause span.
/// * `sink` - Diagnostic sink.
pub fn validate_program_id_identifier(raw_name: &str, span: SourceSpan, sink: &mut DiagnosticSink) {
    if is_c_keyword(raw_name) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name duplicates a 'C' keyword"),
        ));
    } else if raw_name.starts_with([' ', '-']) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name cannot begin with space or hyphen"),
        ));
    } else if raw_name.ends_with([' ', '-']) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name cannot end with space or hyphen"),
        ));
    } else if raw_name.contains(['/', '\\']) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name cannot contain a directory separator"),
        ));
    } else if raw_name.contains('\'') {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name cannot contain an apostrophe"),
        ));
    } else if raw_name.contains('"') {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name cannot contain a quote"),
        ));
    } else if raw_name.len() > 31 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - length exceeds maximum (31)"),
        ));
    }
}

/// Validates compilation-group `PROGRAM-ID` / `FUNCTION-ID` attributes, sibling/nested redefinitions, and `RETURNING` rules (`syn_definition/0001..0003, 0020..0025`).
///
/// # Arguments
///
/// * `group` - Parsed [`CompilationGroup`].
/// * `source_stem` - Optional source file stem without extension.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_compilation_group_definitions(
    group: &CompilationGroup,
    source_stem: Option<&str>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    if let Some(stem) = source_stem {
        validate_source_basename_c_keyword(stem, sink);
    }
    let mut seen_top_progs = BTreeSet::new();
    let mut seen_funcs: BTreeMap<SymbolId, PrototypeKind> = BTreeMap::new();
    for unit in &group.units {
        match unit {
            CompilationUnit::Program(prog) => {
                let mut root_ancestors = Vec::new();
                let mut root_commons = BTreeSet::new();
                let empty_data = BTreeSet::new();
                validate_program_unit_definitions(
                    prog,
                    0,
                    &mut seen_top_progs,
                    (&mut root_ancestors, &mut root_commons, &empty_data),
                    interner,
                    sink,
                );
            }
            CompilationUnit::Function(func) => {
                validate_function_unit_definitions(func, &mut seen_funcs, interner, sink);
            }
            CompilationUnit::Class(_) | CompilationUnit::Interface(_) => {}
        }
    }
}

/// Validates compilation-group `PROGRAM-ID` identifiers, `COMMON` placement, and sibling/nested program redefinitions (`syn_definition/0002..0003, 0020..0021`).
///
/// # Arguments
///
/// * `group` - Parsed [`CompilationGroup`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_program_group_definitions(
    group: &CompilationGroup,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let check_data_vs_prog = dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::ProgramNameRedefinition)
        != Some(&coblang_diag::FeatureDisposition::Ignore);
    let strict_iso_label_clash = matches!(
        dialect.base_dialect,
        Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
    )
    .then(|| dialect.base_dialect.display_label());
    let policy = ProgramDefValidationPolicy {
        check_data_vs_prog,
        strict_iso_label_clash,
    };
    let mut seen_concrete_progs = BTreeSet::new();
    let mut seen_proto_progs = BTreeSet::new();
    for unit in &group.units {
        if let CompilationUnit::Program(prog) = unit {
            let empty_data = BTreeSet::new();
            validate_program_unit_defs_with_policy(
                prog,
                0,
                (&mut seen_concrete_progs, &mut seen_proto_progs, &empty_data),
                policy,
                interner,
                sink,
            );
        }
    }
}

/// Recursively validates `PROGRAM-ID` identifiers, `COMMON` placement, and program/label collisions under `policy`.
///
/// # Arguments
///
/// * `prog` - AST [`ProgramUnit`].
/// * `depth` - Nesting depth (`0` for outermost program).
/// * `seen_and_data` - Mutable `(seen_concrete_progs, seen_proto_progs, enclosing_data)` sets.
/// * `policy` - Active [`ProgramDefValidationPolicy`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_program_unit_defs_with_policy(
    prog: &ProgramUnit,
    depth: usize,
    seen_and_data: (
        &mut BTreeSet<String>,
        &mut BTreeSet<String>,
        &BTreeSet<SymbolId>,
    ),
    policy: ProgramDefValidationPolicy,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (seen_concrete_progs, seen_proto_progs, enclosing_data) = seen_and_data;
    let pid = &prog.identification.program_id;
    let raw = pid
        .raw_name
        .as_deref()
        .or_else(|| interner.resolve_original(pid.name).ok())
        .unwrap_or("");
    let is_synthetic = raw.starts_with("__");
    if !is_synthetic {
        validate_program_id_identifier(raw, pid.span, sink);
    }
    if depth == 0 && pid.attributes.common == CommonVisibility::Common {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            String::from("`COMMON` may only be used in a contained program"),
        ));
    }
    if policy.check_data_vs_prog && depth > 0 && !is_synthetic && enclosing_data.contains(&pid.name)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            format!("redefinition of '{raw}'"),
        ));
        if !seen_concrete_progs.contains(raw) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(pid.span),
                format!("redefinition of program name '{raw}'"),
            ));
        }
    }
    if !is_synthetic {
        let dup_prog = match pid.attributes.prototype {
            PrototypeKind::Concrete => !seen_concrete_progs.insert(String::from(raw)),
            PrototypeKind::Prototype => !seen_proto_progs.insert(String::from(raw)),
        };
        if dup_prog {
            let msg = if depth == 0 {
                format!("redefinition of program ID '{raw}'")
            } else {
                format!("redefinition of program name '{raw}'")
            };
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(pid.span),
                msg,
            ));
        }
    }
    let own_data_names = collect_and_check_prog_name_collisions_policy(
        prog,
        pid.name,
        policy.check_data_vs_prog && !is_synthetic,
        policy.strict_iso_label_clash,
        interner,
        sink,
    );
    let mut merged_data = enclosing_data.clone();
    merged_data.extend(own_data_names);
    let mut isolated_concrete;
    let child_concrete: &mut BTreeSet<String> = if depth == 0 {
        isolated_concrete = seen_concrete_progs.clone();
        &mut isolated_concrete
    } else {
        seen_concrete_progs
    };
    for child in &prog.nested_programs {
        validate_program_unit_defs_with_policy(
            child,
            depth + 1,
            (child_concrete, seen_proto_progs, &merged_data),
            policy,
            interner,
            sink,
        );
    }
}

/// Collects data-item symbols declared in `prog`, optionally warning on data-vs-program collisions and always rejecting procedure-label collisions.
///
/// # Arguments
///
/// * `prog` - AST [`ProgramUnit`].
/// * `prog_sym` - Enclosing `PROGRAM-ID` symbol.
/// * `warn_data_collision` - Whether to emit `W0003Redefinition` when a data item matches `prog_sym`.
/// * `strict_iso_label_clash` - Optional ISO standard label when data-vs-label collisions are rejected (`syn_definition/0035`).
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn collect_and_check_prog_name_collisions_policy(
    prog: &ProgramUnit,
    prog_sym: SymbolId,
    warn_data_collision: bool,
    strict_iso_label_clash: Option<&'static str>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> BTreeSet<SymbolId> {
    let mut data_syms = BTreeSet::new();
    let all_entries = prog
        .data
        .working_storage
        .iter()
        .chain(prog.data.local_storage.iter())
        .chain(prog.data.linkage.iter())
        .chain(prog.data.file_section.iter().flat_map(|fd| &fd.records));
    for entry in all_entries {
        if let coblang_syntax::ast::DataEntryName::Named(sym) = entry.name {
            let _ignored = data_syms.insert(sym);
            if warn_data_collision && sym == prog_sym {
                let lbl = interner.resolve_original(sym).unwrap_or("program");
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0003Redefinition,
                    WarningGroup::Redefinition,
                    Some(entry.span),
                    format!("redefinition of '{lbl}'"),
                ));
            }
        }
    }
    let emit_iso_clash = |sym: SymbolId, sp: SourceSpan, sink_out: &mut DiagnosticSink| {
        if let Some(std_lbl) = strict_iso_label_clash
            && data_syms.contains(&sym)
        {
            let lbl = interner.resolve_original(sym).unwrap_or("label");
            sink_out.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(sp),
                format!(
                    "user-defined word re-used with different type does not conform to {std_lbl}"
                ),
            ));
            sink_out.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                format!("redefinition of '{lbl}' as label-name"),
            ));
        }
    };
    for para in &prog.procedure.paragraphs {
        emit_iso_clash(para.name, para.span, sink);
        if para.name == prog_sym {
            let lbl = interner.resolve_original(para.name).unwrap_or("program");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(para.span),
                format!("redefinition of '{lbl}'"),
            ));
        }
    }
    for sec in &prog.procedure.sections {
        emit_iso_clash(sec.name, sec.span, sink);
        if sec.name == prog_sym && !data_syms.contains(&sec.name) {
            let lbl = interner.resolve_original(sec.name).unwrap_or("program");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sec.span),
                format!("redefinition of '{lbl}'"),
            ));
        }
        for para in &sec.paragraphs {
            emit_iso_clash(para.name, para.span, sink);
            if para.name == prog_sym {
                let lbl = interner.resolve_original(para.name).unwrap_or("program");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(para.span),
                    format!("redefinition of '{lbl}'"),
                ));
            }
        }
    }
    data_syms
}

/// Validates duplicate `SECTION` headers and `SECTION`-vs-`PARAGRAPH` label collisions (`syn_definition/0033..0034`).
///
/// # Arguments
///
/// * `proc_div` - AST [`ProcedureDivision`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_procedure_section_redefinitions(
    proc_div: &ProcedureDivision,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let mut seen_sections = BTreeSet::new();
    let mut seen_paras = BTreeSet::new();
    for para in &proc_div.paragraphs {
        let _ignored = seen_paras.insert(para.name);
    }
    for sec in &proc_div.sections {
        let is_dup_sec = !seen_sections.insert(sec.name) || seen_paras.contains(&sec.name);
        if is_dup_sec {
            let lbl = interner.resolve_original(sec.name).unwrap_or("section");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sec.span),
                format!("redefinition of '{lbl}'"),
            ));
        }
        for para in &sec.paragraphs {
            if seen_sections.contains(&para.name) {
                let lbl = interner.resolve_original(para.name).unwrap_or("paragraph");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(para.span),
                    format!("redefinition of '{lbl}'"),
                ));
            }
            let _ignored = seen_paras.insert(para.name);
        }
    }
}

/// Validates `PROCEDURE DIVISION RETURNING OMITTED` on an executable main program (`syn_definition/0023`).
///
/// # Arguments
///
/// * `entry_role` - Executable main vs callable subprogram compilation role.
/// * `returning_clause` - Whether `RETURNING OMITTED` / `RETURNING NOTHING` was specified.
/// * `proc_span` - `PROCEDURE DIVISION` header span.
/// * `sink` - Diagnostic sink.
pub fn validate_main_program_returning_omitted(
    entry_role: ProgramEntryRole,
    returning_clause: ReturningHeaderClause,
    proc_span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if matches!(entry_role, ProgramEntryRole::ExecutableMain)
        && matches!(returning_clause, ReturningHeaderClause::Omitted)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(proc_span),
            String::from("`RETURNING` clause cannot be `OMITTED` for main program"),
        ));
    }
}

/// Returns the span of the first executable statement in `proc_div`, if present.
///
/// # Arguments
///
/// * `proc_div` - Parsed [`ProcedureDivision`].
pub(super) fn first_proc_division_stmt_span(proc_div: &ProcedureDivision) -> Option<SourceSpan> {
    if let Some(st) = proc_div
        .initial_sentences
        .iter()
        .find_map(|s| s.statements.first())
    {
        return Some(st.span());
    }
    for para in &proc_div.paragraphs {
        if let Some(st) = para.sentences.iter().find_map(|s| s.statements.first()) {
            return Some(st.span());
        }
    }
    for sec in &proc_div.sections {
        if let Some(st) = sec
            .initial_sentences
            .iter()
            .find_map(|s| s.statements.first())
        {
            return Some(st.span());
        }
        for para in &sec.paragraphs {
            if let Some(st) = para.sentences.iter().find_map(|s| s.statements.first()) {
                return Some(st.span());
            }
        }
    }
    None
}

/// Validates `PROCEDURE DIVISION USING` parameter layout on an executable main program (`syn_misc/0129`).
///
/// # Arguments
///
/// * `entry_role` - Executable main vs callable subprogram compilation role.
/// * `proc_div` - Parsed [`ProcedureDivision`].
/// * `scope` - Unit lexical [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] arena.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_main_program_using_params(
    entry_role: ProgramEntryRole,
    proc_div: &ProcedureDivision,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    if !matches!(entry_role, ProgramEntryRole::ExecutableMain)
        || !proc_div.header.chaining_params.is_empty()
    {
        return;
    }
    let Some(first_param) = proc_div.header.using_params.first() else {
        return;
    };
    if let Some(ResolvedSymbol::DataItem(parm_id)) =
        symtab.resolve_symbol_silent(scope, first_param.name, &[])
        && let Some(parm_item) = items.get(parm_id.as_u32() as usize)
    {
        if let Some(&c0_id) = parm_item.children.first()
            && let Some(c0) = items.get(c0_id.as_u32() as usize)
        {
            let is_s16_comp = matches!(
                c0.ty,
                HirType::BinaryInt {
                    byte_width: 2,
                    sign: Signedness::Signed,
                    trunc: TruncationPolicy::TruncateToPic | TruncationPolicy::BinaryNoTrunc,
                    ..
                }
            );
            if !is_s16_comp {
                let lbl = c0
                    .name
                    .and_then(|s| interner.resolve_original(s).ok())
                    .unwrap_or("FILLER");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(c0.span),
                    format!("item '{lbl}' is not a signed 16-bit COMP integer"),
                ));
            }
        }
        if let Some(&c1_id) = parm_item.children.get(1)
            && let Some(c1) = items.get(c1_id.as_u32() as usize)
        {
            let is_display = matches!(
                c1.ty,
                HirType::Group { .. }
                    | HirType::Alphanumeric { .. }
                    | HirType::Alphabetic { .. }
                    | HirType::AlphanumericEdited { .. }
                    | HirType::ZonedDecimal { .. }
                    | HirType::NumericEdited { .. }
            );
            if !is_display {
                let lbl = c1
                    .name
                    .and_then(|s| interner.resolve_original(s).ok())
                    .unwrap_or("FILLER");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(c1.span),
                    format!("item '{lbl}' must be USAGE DISPLAY"),
                ));
            }
        }
    }
    let warn_sp = first_proc_division_stmt_span(proc_div)
        .or(proc_div.span)
        .unwrap_or(first_param.span);
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0006GeneralWarning,
        WarningGroup::Unfinished,
        Some(warn_sp),
        String::from("parameter for main program is not implemented"),
    ));
}

/// Recursively validates `prog` and its contained `nested_programs` (`syn_definition/0002..0003, 0020..0021, 0025`).
///
/// # Arguments
///
/// * `prog` - AST [`ProgramUnit`].
/// * `depth` - Nesting depth (`0` for outermost program).
/// * `sibling_names` - Sibling `PROGRAM-ID` set at `depth`.
/// * `enclosing` - Mutable `(ancestor_prog_names, visible_common_progs, enclosing_data_names)` state.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_program_unit_definitions(
    prog: &ProgramUnit,
    depth: usize,
    sibling_names: &mut BTreeSet<String>,
    enclosing: (&mut Vec<String>, &mut BTreeSet<String>, &BTreeSet<SymbolId>),
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (ancestors, visible_commons, enclosing_data) = enclosing;
    let pid = &prog.identification.program_id;
    let raw = interner.resolve_original(pid.name).unwrap_or("");
    validate_program_id_identifier(raw, pid.span, sink);
    if depth == 0 && pid.attributes.common == CommonVisibility::Common {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            String::from("`COMMON` may only be used in a contained program"),
        ));
    }
    if depth > 0 && enclosing_data.contains(&pid.name) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            format!("redefinition of '{raw}'"),
        ));
    }
    let raw_key = String::from(raw);
    let dup_prog = !sibling_names.insert(raw_key.clone())
        || ancestors.contains(&raw_key)
        || visible_commons.contains(&raw_key);
    if dup_prog {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            format!("redefinition of program name '{raw}'"),
        ));
    }
    if depth > 0 && pid.attributes.common == CommonVisibility::Common {
        let _ignored = visible_commons.insert(raw_key.clone());
    }
    let own_data_names = collect_and_check_prog_name_collisions(prog, pid.name, interner, sink);
    if let Some(ret_sym) = prog.procedure.header.returning {
        let proc_sp = prog.procedure.span.unwrap_or(pid.span);
        validate_returning_target_item(
            ret_sym,
            &prog.procedure.header.using_params,
            &prog.data,
            ReturningSectionPolicy::AnyDataSection,
            proc_sp,
            interner,
            sink,
        );
    }
    let mut merged_data = enclosing_data.clone();
    merged_data.extend(own_data_names);
    ancestors.push(raw_key);
    let mut child_names = BTreeSet::new();
    let mut child_commons = visible_commons.clone();
    for child in &prog.nested_programs {
        validate_program_unit_definitions(
            child,
            depth + 1,
            &mut child_names,
            (ancestors, &mut child_commons, &merged_data),
            interner,
            sink,
        );
    }
    let _ignored = ancestors.pop();
}

/// Collects data-item symbols declared in `prog` and checks data/label collisions against `prog_sym` (`syn_definition/0020..0021`).
///
/// # Arguments
///
/// * `prog` - AST [`ProgramUnit`].
/// * `prog_sym` - Enclosing `PROGRAM-ID` symbol.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn collect_and_check_prog_name_collisions(
    prog: &ProgramUnit,
    prog_sym: SymbolId,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> BTreeSet<SymbolId> {
    let mut data_syms = BTreeSet::new();
    let all_entries = prog
        .data
        .working_storage
        .iter()
        .chain(prog.data.local_storage.iter())
        .chain(prog.data.linkage.iter())
        .chain(prog.data.file_section.iter().flat_map(|fd| &fd.records));
    for entry in all_entries {
        if let coblang_syntax::ast::DataEntryName::Named(sym) = entry.name {
            let _ignored = data_syms.insert(sym);
            if sym == prog_sym {
                let lbl = interner.resolve_original(sym).unwrap_or("program");
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0003Redefinition,
                    WarningGroup::Redefinition,
                    Some(entry.span),
                    format!("redefinition of '{lbl}'"),
                ));
            }
        }
    }
    for para in &prog.procedure.paragraphs {
        if para.name == prog_sym {
            let lbl = interner.resolve_original(para.name).unwrap_or("program");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(para.span),
                format!("redefinition of '{lbl}'"),
            ));
        }
    }
    for sec in &prog.procedure.sections {
        if sec.name == prog_sym {
            let lbl = interner.resolve_original(sec.name).unwrap_or("program");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sec.span),
                format!("redefinition of '{lbl}'"),
            ));
        }
        for para in &sec.paragraphs {
            if para.name == prog_sym {
                let lbl = interner.resolve_original(para.name).unwrap_or("program");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(para.span),
                    format!("redefinition of '{lbl}'"),
                ));
            }
        }
    }
    data_syms
}

/// Validates a `FUNCTION-ID` unit's prototype/definition redefinitions and mandatory `RETURNING` item (`syn_definition/0022..0023, 0025`).
///
/// # Arguments
///
/// * `func` - AST [`FunctionUnit`].
/// * `seen_funcs` - Previously seen function names and their [`PrototypeKind`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_function_unit_definitions(
    func: &FunctionUnit,
    seen_funcs: &mut BTreeMap<SymbolId, PrototypeKind>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let fid = &func.function_id;
    let raw = interner.resolve_original(fid.name).unwrap_or("function");
    if let Some(&prev_kind) = seen_funcs.get(&fid.name) {
        if prev_kind == PrototypeKind::Prototype && fid.prototype == PrototypeKind::Prototype {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(fid.span),
                format!("redefinition of function prototype '{raw}'"),
            ));
        } else if prev_kind == PrototypeKind::Concrete && fid.prototype == PrototypeKind::Concrete {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(fid.span),
                format!("redefinition of function '{raw}'"),
            ));
        }
    } else {
        let _ignored = seen_funcs.insert(fid.name, fid.prototype);
    }
    let proc_sp = func.procedure.span.unwrap_or(fid.span);
    if let Some(ret_sym) = func.procedure.header.returning {
        validate_returning_target_item(
            ret_sym,
            &func.procedure.header.using_params,
            &func.data,
            ReturningSectionPolicy::LinkageOnly,
            proc_sp,
            interner,
            sink,
        );
    } else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(proc_sp),
            String::from("`RETURNING` clause is required for a `FUNCTION`"),
        ));
    }
}

/// Validates `PROCEDURE DIVISION RETURNING ret_sym` linkage, level, `OCCURS`, `REDEFINES`, and `USING` rules (`syn_definition/0025`).
///
/// # Arguments
///
/// * `ret_sym` - `RETURNING` target symbol.
/// * `using_params` - Formal `USING` parameters of the `PROCEDURE DIVISION`.
/// * `data` - Unit `DATA DIVISION`.
/// * `section_policy` - Whether `ret_sym` must reside in `LINKAGE SECTION`.
/// * `proc_span` - `PROCEDURE DIVISION` header span for diagnostics.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_returning_target_item(
    ret_sym: SymbolId,
    using_params: &[coblang_syntax::ast::UsingParam],
    data: &coblang_syntax::ast::DataDivision,
    section_policy: ReturningSectionPolicy,
    proc_span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let lbl = interner.resolve_original(ret_sym).unwrap_or("RETURNING");
    if using_params.iter().any(|u| u.name == ret_sym) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(proc_span),
            format!("'{lbl}' `USING` item duplicates `RETURNING` item"),
        ));
    }
    let linkage_hit = data
        .linkage
        .iter()
        .find(|e| e.name == coblang_syntax::ast::DataEntryName::Named(ret_sym));
    let other_hit = data
        .working_storage
        .iter()
        .chain(&data.local_storage)
        .find(|e| e.name == coblang_syntax::ast::DataEntryName::Named(ret_sym));
    if matches!(section_policy, ReturningSectionPolicy::LinkageOnly) && linkage_hit.is_none() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(proc_span),
            String::from("`RETURNING` item is not defined in `LINKAGE SECTION`"),
        ));
        return;
    }
    if let Some(entry) = linkage_hit.or(other_hit) {
        let lvl = entry.level.as_u8();
        if lvl != 1 && lvl != 77 {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(proc_span),
                String::from("`RETURNING` item must have level `01` or `77`"),
            ));
        }
        if entry.occurs.is_some() {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(proc_span),
                format!("`RETURNING` item '{lbl}' should not have `OCCURS`"),
            ));
        }
        if entry.redefines.is_some() {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(proc_span),
                format!("'{lbl}' `REDEFINES` field not allowed here"),
            ));
        }
    }
}

/// Validates duplicate `SECTION`/`PARAGRAPH` labels and COBOL-2014 variable/label reuse (`syn_definition/0033..0035`).
///
/// # Arguments
///
/// * `proc_div` - AST [`ProcedureDivision`].
/// * `scope` - Unit lexical [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_procedure_division_labels(
    proc_div: &ProcedureDivision,
    scope: ScopeId,
    symtab: &SymbolTable,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let mut ctx = LabelValidationCtx {
        scope,
        symtab,
        dialect,
        interner,
        sink,
    };
    let mut seen_sections = BTreeSet::new();
    let mut seen_unsectioned = BTreeSet::new();
    for para in &proc_div.paragraphs {
        check_label_redefinition_and_var_clash(
            para.name,
            para.span,
            &mut seen_unsectioned,
            &mut ctx,
        );
    }
    for sec in &proc_div.sections {
        if seen_unsectioned.contains(&sec.name) {
            let _ignored = seen_sections.insert(sec.name);
        }
        check_label_redefinition_and_var_clash(sec.name, sec.span, &mut seen_sections, &mut ctx);
        let mut seen_in_sec = BTreeSet::new();
        let _ignored = seen_in_sec.insert(sec.name);
        for para in &sec.paragraphs {
            check_label_redefinition_and_var_clash(
                para.name,
                para.span,
                &mut seen_in_sec,
                &mut ctx,
            );
        }
    }
}

/// Checks a single section or paragraph label for duplicate definition and COBOL-2014 data-name collision.
///
/// # Arguments
///
/// * `name` - Section or paragraph symbol.
/// * `span` - Header span.
/// * `seen` - Set of labels already declared in the current namespace.
/// * `ctx` - Shared [`LabelValidationCtx`].
pub(super) fn check_label_redefinition_and_var_clash(
    name: SymbolId,
    span: SourceSpan,
    seen: &mut BTreeSet<SymbolId>,
    ctx: &mut LabelValidationCtx<'_>,
) {
    let lbl = ctx.interner.resolve_original(name).unwrap_or("label");
    if !seen.insert(name) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("redefinition of '{lbl}'"),
        ));
    }
    if matches!(
        ctx.dialect.base_dialect,
        Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
    ) && ctx
        .symtab
        .scope(ctx.scope)
        .is_some_and(|sc| sc.by_name.contains_key(&name))
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            String::from(
                "user-defined word re-used with different type does not conform to ISO COBOL",
            ),
        ));
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("redefinition of '{lbl}' as label-name"),
        ));
    }
}

/// Checks whether `required` is an ordered subsequence of `actual` ancestor qualifiers.
///
/// # Arguments
///
/// * `actual` - Candidate's full ancestor chain from immediate parent outward.
/// * `required` - User-supplied `IN`/`OF` qualifiers from immediate outward.
#[must_use]
pub(super) fn qualifiers_match(actual: &[SymbolId], required: &[SymbolId]) -> bool {
    if required.is_empty() {
        return true;
    }
    let mut act_iter = actual.iter();
    for req in required {
        if !act_iter.any(|a| a == req) {
            return false;
        }
    }
    true
}

/// Builds the 11 standard 132-byte `DEBUG-ITEM` subfield specifications.
pub(super) fn build_debug_item_subfields() -> [DebugSubfieldSpec; 11] {
    let sub_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::SeparateLeading,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let space_val = Some(HirConstValue::Figurative(HirFigurative::Space));
    let zero_val = Some(HirConstValue::Figurative(HirFigurative::Zero));
    let alnum = |byte_len: u32| HirType::Alphanumeric {
        byte_len,
        justified: JustifiedSpec::Left,
    };
    [
        (Some("DEBUG-LINE"), 0, 6, alnum(6), space_val.clone()),
        (None, 6, 1, alnum(1), space_val.clone()),
        (Some("DEBUG-NAME"), 7, 30, alnum(30), space_val.clone()),
        (None, 37, 1, alnum(1), space_val.clone()),
        (Some("DEBUG-SUB-1"), 38, 5, sub_ty.clone(), zero_val.clone()),
        (None, 43, 1, alnum(1), space_val.clone()),
        (Some("DEBUG-SUB-2"), 44, 5, sub_ty.clone(), zero_val.clone()),
        (None, 49, 1, alnum(1), space_val.clone()),
        (Some("DEBUG-SUB-3"), 50, 5, sub_ty, zero_val),
        (None, 55, 1, alnum(1), space_val.clone()),
        (Some("DEBUG-CONTENTS"), 56, 76, alnum(76), space_val),
    ]
}
