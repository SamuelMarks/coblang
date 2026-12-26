//! Cohesive `corresponding_and_init` submodule for `lower_hir`.

use super::{
    FinalizeProgramCollections, GroupLowerEnv, LoweredUnitBodyArtifacts, StmtExceptionCheckPolicy,
    UnitAstSlice, UnitLowerCtx, resolve_place, resolve_using_param_slice,
};
use crate::layout::SolvedDataLayout;
use crate::m8_flow::lower_sentence_list;
use crate::picture::PictureContext;
use crate::symbols::{ProcedureEntry, ResolvedSymbol, SymbolCandidate, SymbolTable};
use coblang_common::{
    DataItemId, ProcedureId, ProgramUnitId, Result, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, OdoSlidePolicy, PerformReturnStyle,
    SymbolInterner,
};
use coblang_hir::{
    DataCategory, HirAlphabetTable, HirBinOp, HirCondition, HirConstValue, HirDataItem, HirExpr,
    HirFileConnector, HirInitialState, HirOdoSlideMode, HirParagraph, HirPerformStyle, HirProcKind,
    HirProgram, HirProgramFormatting, HirRecursivity, HirRelOp, HirStmt, HirSwitchSpec,
    HirTruthValue,
};
use coblang_syntax::ast::{
    DataRef, EnvironmentDivision, GlobalVisibility, InitialState, ProcedureDivision, Recursivity,
};
use std::collections::BTreeSet;

/// Runs report, screen, `M13` exception, and procedure-division HIR lowering over an initialized [`UnitLowerCtx`].
///
/// # Arguments
///
/// * `parts` - Parsed unit AST slice.
/// * `unit_id` - Current [`ProgramUnitId`].
/// * `normal_proc_cnt` - Number of non-declarative procedures.
/// * `pic_ctx` - Active [`PictureContext`].
/// * `inherited_ec_decls` - Inherited `GLOBAL` `EC-*` declarative bindings from enclosing parents.
/// * `cats_and_turns` - `(report_catalog, screen_catalog, turn_directives)` tuple.
/// * `lctx` - Initialized [`UnitLowerCtx`].
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `M13` exception rule interning fails.
pub(super) fn run_unit_lowering_pipeline(
    parts: &UnitAstSlice<'_>,
    unit_id: ProgramUnitId,
    normal_proc_cnt: u32,
    pic_ctx: PictureContext,
    inherited_ec_decls: &[coblang_hir::HirEcDeclarativeRule],
    cats_and_turns: (
        &crate::m18_report::UnitReportCatalog,
        &crate::m19_screen::UnitScreenCatalog,
        &[coblang_pp::TurnDirectiveRecord],
    ),
    lctx: &mut UnitLowerCtx<'_>,
) -> Result<(
    LoweredUnitBodyArtifacts,
    coblang_hir::HirM13UnitSpec,
    crate::m13_exceptions::UnitDebugInstrumentationPlan,
)> {
    let (report_catalog, screen_catalog, turn_directives) = cats_and_turns;
    let r_plans = crate::m18_report::lower_unit_report_plans(parts.data, report_catalog, lctx);
    let (s_plans, s_regs) = crate::m19_screen::lower_unit_screen_plans(
        parts.env,
        parts.data,
        pic_ctx,
        screen_catalog,
        lctx,
    );
    lctx.unit_turns =
        crate::m13_exceptions::collect_unit_turn_directives(turn_directives, parts.span, lctx);
    let (spec, dplan) = crate::m13_exceptions::build_m13_unit_rules(
        unit_id,
        parts.env.configuration.debugging_mode,
        parts.proc_div,
        normal_proc_cnt,
        inherited_ec_decls,
        lctx,
    )?;
    let raising_opt = crate::cobol2014::resolve_unit_raising_spec(&parts.proc_div.header, lctx);
    lctx.stmt_ec_policy = compute_stmt_ec_policy(parts.proc_div, &spec, lctx);
    let (mut es, mut ps) = lower_procedure_division(parts.proc_div, lctx);
    crate::cobol2023::expand_unit_async_performs(&mut es, &mut ps);
    crate::cobol2023::prepend_optional_apply_commit_scope(parts.env, &mut es, lctx);
    crate::cobol2014::prepend_optional_raising_contract(raising_opt, &mut es);
    emit_dangling_linkage_warnings(parts.proc_div, lctx);
    Ok(((r_plans, s_plans, s_regs, es, ps), spec, dplan))
}

/// Collects file symbols declared with `WITH LOCK ON MULTIPLE RECORDS` in `env`.
///
/// # Arguments
///
/// * `env` - Unit [`EnvironmentDivision`].
#[must_use]
pub(super) fn collect_multi_record_lock_files(env: &EnvironmentDivision) -> BTreeSet<SymbolId> {
    env.input_output
        .file_control
        .iter()
        .filter(|fc| {
            fc.syntax_meta.lock_cardinality
                == coblang_syntax::ast::LockRecordCardinality::MultipleRecords
        })
        .map(|fc| fc.file_name)
        .collect()
}

/// Determines whether post-statement `HirStmt::CheckException` nodes are required for a unit.
///
/// # Arguments
///
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `spec` - Resolved [`coblang_hir::HirM13UnitSpec`].
/// * `lctx` - Active [`UnitLowerCtx`].
pub(super) fn compute_stmt_ec_policy(
    proc_div: &ProcedureDivision,
    spec: &coblang_hir::HirM13UnitSpec,
    lctx: &UnitLowerCtx<'_>,
) -> StmtExceptionCheckPolicy {
    let any_fatal_cli_ec = lctx.dialect.bounds_checks.subscript
        == coblang_diag::BoundCheckToggle::EnabledFatal
        || lctx.dialect.bounds_checks.refmod == coblang_diag::BoundCheckToggle::EnabledFatal
        || lctx.dialect.bounds_checks.odo == coblang_diag::BoundCheckToggle::EnabledFatal;
    let observes_nonfatal_ec = lctx.dialect.base_dialect == coblang_common::Dialect::Cobol2023
        && crate::m13_exceptions::proc_div_observes_last_exception(proc_div, lctx.interner);
    if !spec.ec_declaratives.is_empty()
        || !lctx.unit_turns.is_empty()
        || any_fatal_cli_ec
        || observes_nonfatal_ec
        || proc_div.header.raising_span.is_some()
    {
        StmtExceptionCheckPolicy::EmitChecks
    } else {
        StmtExceptionCheckPolicy::None
    }
}

/// Assembles a completed [`HirProgram`] from solved divisions, procedures, and dialect flags.
///
/// # Arguments
///
/// * `parts` - Unit AST divisions.
/// * `meta` - `(unit_id, scope, pic_ctx, fallthrough_limit_pid)` tuple.
/// * `sn_tables` - Lowered `SPECIAL-NAMES` tables.
/// * `layout` - Solved `DATA DIVISION` layout.
/// * `files` - Resolved file connectors.
/// * `collections` - Lowered reports, screens, entry statements, procedures, and declaratives.
/// * `env` - Group lowering environment.
pub(super) fn finalize_hir_program(
    parts: &UnitAstSlice<'_>,
    meta: (ProgramUnitId, ScopeId, PictureContext, Option<ProcedureId>),
    sn_tables: crate::special_names_hir::LoweredSpecialNames,
    layout: SolvedDataLayout,
    files: Vec<HirFileConnector>,
    collections: FinalizeProgramCollections,
    env: &mut GroupLowerEnv<'_>,
) -> HirProgram {
    let (unit_id, scope, pic_ctx, fallthrough_limit_pid) = meta;
    let (
        reports,
        report_plans,
        screen_plans,
        screen_special_regs,
        mut entry_statements,
        mut procedures,
        declaratives,
    ) = collections;
    crate::cobol2014::finalize_unit_dynamic_tables(&layout, &mut entry_statements, &mut procedures);
    let formatting = build_program_formatting(pic_ctx, env.dialect);
    let perform_style = match env.dialect.perform_style {
        PerformReturnStyle::IsoStack => HirPerformStyle::IsoStack,
        PerformReturnStyle::OsVsContinuation => HirPerformStyle::OsVsContinuation,
    };
    let odo_slide = match env.dialect.odo_slide {
        OdoSlidePolicy::FixedMaxOffsets => HirOdoSlideMode::FixedOffsets,
        OdoSlidePolicy::SlideVariablyLocated => HirOdoSlideMode::SlideOffsets,
    };
    let recursivity = if parts.attrs.recursive == Recursivity::Recursive
        || env.dialect.recursive_check_policy == coblang_diag::RecursiveCheckPolicy::Disabled
    {
        HirRecursivity::Recursive
    } else {
        HirRecursivity::NonRecursive
    };
    let initial_state = match parts.attrs.initial {
        InitialState::Resident => HirInitialState::RetainStorage,
        InitialState::Initial => HirInitialState::ResetInitial,
    };
    let (using_params, returning_item) = resolve_proc_header_params(
        &parts.proc_div.header,
        &parts.data.linkage,
        parts.span,
        scope,
        &env.symtab,
        env.interner,
        env.sink,
    );
    if parts.proc_div.span.is_some() {
        validate_any_length_formal_params(
            (&parts.data.linkage, &layout.items),
            (&using_params, returning_item),
            (&entry_statements, &procedures),
            env.interner,
            env.sink,
        );
    }
    let segment_limit = parts
        .env
        .configuration
        .segment_limit
        .unwrap_or(50)
        .clamp(1, 50);
    let arithmetic_mode = map_ast_arithmetic_mode(parts.arithmetic_mode);
    HirProgram {
        id: unit_id,
        scope,
        name: parts.name,
        formatting,
        arithmetic_mode,
        perform_style,
        segment_limit,
        odo_slide,
        recursivity,
        initial_state,
        alphabets: sn_tables.alphabets,
        collating_sequence: sn_tables.collating_sequence,
        custom_classes: sn_tables.custom_classes,
        switches: sn_tables.switches,
        files,
        data_items: layout.items,
        table_init_values: layout.table_init_values,
        pic_l_depending: layout.pic_l_depending,
        conditions_88: layout.conditions_88,
        reports,
        comm_cds: layout.comm_cds,
        report_plans,
        screen_plans,
        screen_special_regs,
        using_params,
        returning_item,
        entry_statements,
        procedures,
        fallthrough_limit_pid,
        declaratives,
        nested: Vec::new(),
        span: parts.span,
    }
}

/// Maps an optional AST [`coblang_syntax::ast::ArithmeticMode`] to [`coblang_hir::HirArithmeticMode`].
///
/// # Arguments
///
/// * `mode` - Parsed `OPTIONS. ARITHMETIC IS ...` clause value.
#[must_use]
pub(super) const fn map_ast_arithmetic_mode(
    mode: Option<coblang_syntax::ast::ArithmeticMode>,
) -> coblang_hir::HirArithmeticMode {
    match mode {
        None | Some(coblang_syntax::ast::ArithmeticMode::Native) => {
            coblang_hir::HirArithmeticMode::Native
        }
        Some(coblang_syntax::ast::ArithmeticMode::Standard) => {
            coblang_hir::HirArithmeticMode::Standard
        }
        Some(coblang_syntax::ast::ArithmeticMode::StandardBinary) => {
            coblang_hir::HirArithmeticMode::StandardBinary
        }
        Some(coblang_syntax::ast::ArithmeticMode::StandardDecimal) => {
            coblang_hir::HirArithmeticMode::StandardDecimal
        }
    }
}

/// Emits `E0008TypeMismatch` when a `MOVE` targets a read-only special register (`CURRENT-DATE`, `TIME-OF-DAY`).
///
/// # Arguments
///
/// * `dst_id` - Destination [`DataItemId`].
/// * `span` - `MOVE` statement span.
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn reject_readonly_special_register_move_target(
    dst_id: DataItemId,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if ctx
        .layout
        .items
        .get(dst_id.as_u32() as usize)
        .is_some_and(|it| {
            it.section == coblang_hir::HirStorageSection::SpecialRegister
                && it
                    .name
                    .and_then(|s| ctx.interner.resolve_canonical(s).ok())
                    .is_some_and(|c| matches!(c, "CURRENT-DATE" | "TIME-OF-DAY"))
        })
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("invalid MOVE statement: target is a read-only special register"),
        ));
    }
}

/// Emits `E0008TypeMismatch` if either binary arithmetic operand carries a `TYPEDEF IS STRONG` nominal type.
///
/// # Arguments
///
/// * `l_hir` - Lowered LHS [`HirExpr`].
/// * `l_span` - LHS [`SourceSpan`].
/// * `r_hir` - Lowered RHS [`HirExpr`].
/// * `r_span` - RHS [`SourceSpan`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn reject_strong_typedef_arith_operands(
    l_hir: &HirExpr,
    l_span: SourceSpan,
    r_hir: &HirExpr,
    r_span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    for (h_op, sp_op) in [(l_hir, l_span), (r_hir, r_span)] {
        if let Some(st) = crate::typecheck::resolve_hir_expr_strong_type(
            h_op,
            &ctx.layout.items,
            ctx.udf_sigs,
            ctx.interner,
        ) {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(sp_op),
                format!("STRONG TYPEDEF '{st}' item is not permitted in arithmetic expression"),
            ));
        }
    }
}

/// Constant-folds or lowers a `HirBinOp::Concat` (`&`) alphanumeric concatenation expression.
///
/// # Arguments
///
/// * `l_hir` - Lowered LHS [`HirExpr`].
/// * `r_hir` - Lowered RHS [`HirExpr`].
/// * `span` - Concatenation [`SourceSpan`].
#[must_use]
pub(super) fn lower_concat_hir_expr(
    l_hir: HirExpr,
    r_hir: HirExpr,
    span: SourceSpan,
) -> (HirExpr, DataCategory) {
    if let (
        HirExpr::Const {
            value: HirConstValue::Bytes(lb),
            ..
        },
        HirExpr::Const {
            value: HirConstValue::Bytes(rb),
            ..
        },
    ) = (&l_hir, &r_hir)
    {
        let mut merged = Vec::with_capacity(lb.len() + rb.len());
        merged.extend_from_slice(lb);
        merged.extend_from_slice(rb);
        return (
            HirExpr::Const {
                value: HirConstValue::Bytes(merged),
                span,
            },
            DataCategory::Alphanumeric,
        );
    }
    (
        HirExpr::Binary {
            op: HirBinOp::Concat,
            lhs: Box::new(l_hir),
            rhs: Box::new(r_hir),
            span,
        },
        DataCategory::Alphanumeric,
    )
}

/// Expands a bare `PIC 1(n)` (`USAGE BIT`) data-item reference used as a boolean condition (`bit_var != B"0"`).
///
/// # Arguments
///
/// * `dref` - Bit-item [`DataRef`].
/// * `ctx` - Mutable [`UnitLowerCtx`].
pub(super) fn expand_bit_item_condition_ref(
    dref: &DataRef,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirCondition {
    resolve_place(dref, ctx).map_or(HirCondition::BoolConst(HirTruthValue::False), |pl| {
        let lhs = HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
            coblang_hir::HirBitExpr::Place(Box::new(pl)),
        ))));
        let rhs = HirExpr::M20(Box::new(coblang_hir::HirM20Expr::Bit(Box::new(
            coblang_hir::HirBitExpr::Literal {
                bits: vec![b'0'],
                span: dref.span,
            },
        ))));
        HirCondition::Compare {
            op: HirRelOp::Ne,
            lhs,
            rhs,
        }
    })
}

/// Resolves `PROCEDURE DIVISION USING / CHAINING / RETURNING` header symbols into [`coblang_hir::HirUsingParam`]s.
///
/// # Arguments
///
/// * `header` - Parsed [`coblang_syntax::ast::ProcedureHeader`].
/// * `linkage` - Parsed `LINKAGE SECTION` entries.
/// * `prog_span` - Enclosing program span.
/// * `scope` - Program lexical scope.
/// * `symtab` - Symbol table.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn resolve_proc_header_params(
    header: &coblang_syntax::ast::ProcedureHeader,
    linkage: &[coblang_syntax::ast::DataEntry],
    prog_span: SourceSpan,
    scope: ScopeId,
    symtab: &SymbolTable,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> (Vec<coblang_hir::HirUsingParam>, Option<DataItemId>) {
    use coblang_hir::{
        HirParamLengthMode, HirParamOptionality, HirParamSource, HirPassingMode, HirUsingParam,
    };

    let mut using_out =
        resolve_using_param_slice(&header.using_params, linkage, scope, symtab, interner, sink);
    for &ch_sym in &header.chaining_params {
        if let Some(ResolvedSymbol::DataItem(item)) =
            symtab.resolve_symbol(scope, ch_sym, &[], prog_span, interner, sink)
        {
            using_out.push(HirUsingParam {
                source: HirParamSource::Chaining,
                mode: HirPassingMode::ByReference,
                optionality: HirParamOptionality::Required,
                length_mode: HirParamLengthMode::Fixed,
                item,
                span: prog_span,
            });
        }
    }
    let ret_item = header.returning.and_then(|rsym| {
        if interner.resolve_canonical(rsym).ok() == Some("OMITTED") {
            return None;
        }
        match symtab.resolve_symbol(scope, rsym, &[], prog_span, interner, sink) {
            Some(ResolvedSymbol::DataItem(id)) => Some(id),
            _ => None,
        }
    });
    (using_out, ret_item)
}

/// Recursively collects [`DataItemId`]s bound by `HirStmt::AltEntry` (`ENTRY ... USING`) statements.
///
/// # Arguments
///
/// * `stmts` - Statement list to scan.
/// * `out` - Accumulator set of formal parameter [`DataItemId`]s.
pub(super) fn collect_alt_entry_formal_items(stmts: &[HirStmt], out: &mut BTreeSet<DataItemId>) {
    for stmt in stmts {
        match stmt {
            HirStmt::AltEntry(spec) => {
                out.extend(spec.using_params.iter().map(|p| p.item));
            }
            HirStmt::Sentence { body, .. } => collect_alt_entry_formal_items(body, out),
            HirStmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_alt_entry_formal_items(then_body, out);
                collect_alt_entry_formal_items(else_body, out);
            }
            HirStmt::Loop {
                body, cycle_step, ..
            } => {
                collect_alt_entry_formal_items(body, out);
                collect_alt_entry_formal_items(cycle_step, out);
            }
            _ => {}
        }
    }
}

/// Validates that every `LINKAGE SECTION` `ANY LENGTH` / `ANY NUMERIC` item is a formal parameter (`syn_misc/0055`).
///
/// # Arguments
///
/// * `data` - `(linkage_entries, solved_hir_items)` pair.
/// * `header_params` - `(using_params, returning_item)` pair from `PROCEDURE DIVISION`.
/// * `proc_body` - `(entry_statements, procedures)` pair scanned for `ENTRY ... USING`.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_any_length_formal_params(
    data: (&[coblang_syntax::ast::DataEntry], &[HirDataItem]),
    header_params: (&[coblang_hir::HirUsingParam], Option<DataItemId>),
    proc_body: (&[HirStmt], &[HirParagraph]),
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    use coblang_syntax::ast::{DataEntryName, LengthVariability};

    let (linkage, items) = data;
    let (using_params, returning_item) = header_params;
    let (entry_statements, procedures) = proc_body;

    let mut formal_items: BTreeSet<DataItemId> = using_params.iter().map(|p| p.item).collect();
    if let Some(ret_id) = returning_item {
        formal_items.insert(ret_id);
    }
    collect_alt_entry_formal_items(entry_statements, &mut formal_items);
    for proc_def in procedures {
        collect_alt_entry_formal_items(&proc_def.statements, &mut formal_items);
    }
    let formal_syms: BTreeSet<SymbolId> = formal_items
        .into_iter()
        .filter_map(|id| items.get(id.as_u32() as usize).and_then(|it| it.name))
        .collect();
    for entry in linkage {
        if matches!(
            entry.flags.length_mode,
            LengthVariability::AnyLength | LengthVariability::AnyNumeric
        ) && let DataEntryName::Named(sym) = entry.name
            && !formal_syms.contains(&sym)
        {
            let orig = interner.resolve_original(sym).unwrap_or("item");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(entry.span),
                format!("'{orig}' ANY LENGTH item must be a formal parameter"),
            ));
        }
    }
}

/// Derives [`HirProgramFormatting`] from `SPECIAL-NAMES` `PictureContext` and `DialectConfig`.
///
/// # Arguments
///
/// * `pic_ctx` - Active `SPECIAL-NAMES` picture context.
/// * `dialect` - Active dialect configuration.
#[must_use]
pub(super) fn build_program_formatting(
    pic_ctx: PictureContext,
    dialect: &DialectConfig,
) -> HirProgramFormatting {
    crate::m17_charset::build_m17_program_formatting(pic_ctx, dialect)
}

/// Lowers all sentences, paragraphs, sections, and declaratives inside `proc_div`.
///
/// # Arguments
///
/// * `proc_div` - AST procedure division.
/// * `lctx` - Unit lowering context.
pub(super) fn lower_procedure_division(
    proc_div: &ProcedureDivision,
    lctx: &mut UnitLowerCtx<'_>,
) -> (Vec<HirStmt>, Vec<HirParagraph>) {
    lctx.decl_region = crate::m13_exceptions::DeclarativeRegion::NormalBody;
    lctx.active_proc_label.clear();
    let mut entry_statements = Vec::new();
    let proc_start_off = proc_div.span.map_or(0, |s| s.start.as_u32());
    lctx.flush_turns_up_to(proc_start_off, &mut entry_statements);
    entry_statements.extend(lower_sentence_list(&proc_div.initial_sentences, lctx));
    let mut procedures = Vec::new();
    let mut proc_idx = 0_u32;

    for para in &proc_div.paragraphs {
        let pid = ProcedureId::new(proc_idx);
        proc_idx += 1;
        lctx.active_proc_label = lctx
            .interner
            .resolve_original(para.name)
            .unwrap_or("")
            .to_owned();
        let mut statements = Vec::new();
        lctx.emit_lexical_turn_sync(para.span.start.as_u32(), &mut statements);
        statements.extend(lower_sentence_list(&para.sentences, lctx));
        procedures.push(HirParagraph {
            id: pid,
            name: para.name,
            kind: HirProcKind::Paragraph,
            segment_priority: 0,
            section_end: pid,
            statements,
            span: para.span,
        });
    }

    for sec in &proc_div.sections {
        let sec_prio = sec.segment_priority.unwrap_or(0).min(99);
        let sec_pid = ProcedureId::new(proc_idx);
        let para_count = u32::try_from(sec.paragraphs.len()).unwrap_or(0);
        let sec_last_pid = ProcedureId::new(proc_idx + para_count);
        proc_idx += 1;
        let sec_label = lctx
            .interner
            .resolve_original(sec.name)
            .unwrap_or("")
            .to_owned();
        lctx.active_proc_label.clone_from(&sec_label);
        let mut sec_stmts = Vec::new();
        lctx.emit_lexical_turn_sync(sec.span.start.as_u32(), &mut sec_stmts);
        sec_stmts.extend(lower_sentence_list(&sec.initial_sentences, lctx));
        procedures.push(HirParagraph {
            id: sec_pid,
            name: sec.name,
            kind: HirProcKind::SectionHeader,
            segment_priority: sec_prio,
            section_end: sec_last_pid,
            statements: sec_stmts,
            span: sec.span,
        });
        for para in &sec.paragraphs {
            let pid = ProcedureId::new(proc_idx);
            proc_idx += 1;
            let p_orig = lctx.interner.resolve_original(para.name).unwrap_or("");
            lctx.active_proc_label = format!("{p_orig} OF {sec_label}");
            let mut statements = Vec::new();
            lctx.emit_lexical_turn_sync(para.span.start.as_u32(), &mut statements);
            statements.extend(lower_sentence_list(&para.sentences, lctx));
            procedures.push(HirParagraph {
                id: pid,
                name: para.name,
                kind: HirProcKind::Paragraph,
                segment_priority: sec_prio,
                section_end: sec_last_pid,
                statements,
                span: para.span,
            });
        }
    }

    lower_declarative_sections(&proc_div.declaratives, &mut proc_idx, &mut procedures, lctx);

    (entry_statements, procedures)
}

/// Lowers `DECLARATIVES` sections and their subordinate paragraphs into [`HirParagraph`] entries.
///
/// # Arguments
///
/// * `declaratives` - Parsed `DECLARATIVES` sections.
/// * `proc_idx` - Monotonic `ProcedureId` counter.
/// * `procedures` - Output [`HirParagraph`] accumulator.
/// * `lctx` - Unit lowering context.
pub(super) fn lower_declarative_sections(
    declaratives: &[coblang_syntax::ast::DeclarativeSection],
    proc_idx: &mut u32,
    procedures: &mut Vec<HirParagraph>,
    lctx: &mut UnitLowerCtx<'_>,
) {
    lctx.decl_region = crate::m13_exceptions::DeclarativeRegion::InDeclaratives;
    for decl in declaratives {
        let decl_pid = ProcedureId::new(*proc_idx);
        *proc_idx += 1;
        let decl_label = lctx
            .interner
            .resolve_original(decl.name)
            .unwrap_or("")
            .to_owned();
        lctx.active_proc_label.clone_from(&decl_label);
        let mut decl_stmts = Vec::new();
        lctx.emit_lexical_turn_sync(decl.span.start.as_u32(), &mut decl_stmts);
        decl_stmts.extend(lower_sentence_list(&decl.initial_sentences, lctx));
        let para_count = u32::try_from(decl.paragraphs.len()).unwrap_or(0);
        let decl_last_pid = ProcedureId::new(decl_pid.as_u32() + para_count);
        procedures.push(HirParagraph {
            id: decl_pid,
            name: decl.name,
            kind: HirProcKind::SectionHeader,
            segment_priority: 0,
            section_end: decl_last_pid,
            statements: decl_stmts,
            span: decl.span,
        });
        for para in &decl.paragraphs {
            let pid = ProcedureId::new(*proc_idx);
            *proc_idx += 1;
            let p_orig = lctx.interner.resolve_original(para.name).unwrap_or("");
            lctx.active_proc_label = format!("{p_orig} OF {decl_label}");
            let mut statements = Vec::new();
            lctx.emit_lexical_turn_sync(para.span.start.as_u32(), &mut statements);
            statements.extend(lower_sentence_list(&para.sentences, lctx));
            procedures.push(HirParagraph {
                id: pid,
                name: para.name,
                kind: HirProcKind::Paragraph,
                segment_priority: 0,
                section_end: decl_last_pid,
                statements,
                span: para.span,
            });
        }
    }
}

/// Registers `SPECIAL-NAMES` alphabets, classes, symbolic characters, switches, and devices in `symtab`.
///
/// # Arguments
///
/// * `env` - AST environment division.
/// * `alphabets` - Compiled `SPECIAL-NAMES` alphabet tables.
/// * `switches` - Compiled `SPECIAL-NAMES` switch specifications.
/// * `scope` - Owning scope.
/// * `symtab` - Symbol table.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner.
pub(super) fn register_special_names(
    env: &EnvironmentDivision,
    alphabets: &[HirAlphabetTable],
    switches: &[HirSwitchSpec],
    scope: ScopeId,
    symtab: &mut SymbolTable,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) {
    let sn = &env.configuration.special_names;
    symtab.scope_mut(scope).into_iter().for_each(|sc| {
        for cls in &sn.classes {
            sc.custom_classes.insert(cls.name);
        }
        for alpha in &sn.alphabets {
            sc.alphabets.insert(alpha.name);
        }
    });
    for dev in &sn.devices {
        symtab.register_device_mnemonic(scope, dev.mnemonic, dev.system_device);
    }
    for sw in switches {
        for (opt_sym, expected) in [
            (sw.on_cond, HirTruthValue::True),
            (sw.off_cond, HirTruthValue::False),
            (sw.mnemonic, HirTruthValue::True),
        ] {
            if let Some(cond_sym) = opt_sym {
                symtab.insert_symbol(
                    scope,
                    cond_sym,
                    SymbolCandidate {
                        target: ResolvedSymbol::SwitchCondition {
                            switch_index: sw.index,
                            expected,
                        },
                        qualifiers: Vec::new(),
                        visibility: GlobalVisibility::Local,
                    },
                );
            }
        }
    }
    for sym_ch in &sn.symbolic_chars {
        for (nm, ord_sym) in sym_ch.names.iter().zip(&sym_ch.ordinals) {
            let ord_one_based = interner
                .resolve_original(*ord_sym)
                .ok()
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(1);
            let ord_u8 = crate::m17_charset::resolve_symbolic_char_byte(
                ord_one_based,
                sym_ch.alphabet,
                alphabets,
            );
            symtab.insert_symbol(
                scope,
                *nm,
                SymbolCandidate {
                    target: ResolvedSymbol::Constant(HirConstValue::Bytes(vec![ord_u8])),
                    qualifiers: Vec::new(),
                    visibility: GlobalVisibility::Local,
                },
            );
        }
    }
    for loc_decl in &sn.locales {
        let loc_str = interner
            .resolve_original(loc_decl.locale_name)
            .unwrap_or("C");
        symtab.insert_symbol(
            scope,
            loc_decl.mnemonic,
            SymbolCandidate {
                target: ResolvedSymbol::Constant(HirConstValue::Bytes(loc_str.as_bytes().to_vec())),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    for sc_decl in &sn.symbolic_constants {
        if let Some(cval) =
            crate::m17_charset::atom_to_hir_const_m17(&sc_decl.value, scope, symtab, dialect)
        {
            symtab.insert_symbol(
                scope,
                sc_decl.name,
                SymbolCandidate {
                    target: ResolvedSymbol::Constant(cval),
                    qualifiers: Vec::new(),
                    visibility: GlobalVisibility::Local,
                },
            );
        }
    }
}

/// Extracts [`PictureContext`] (`DECIMAL-POINT` & `CURRENCY`) from `SPECIAL-NAMES`.
///
/// # Arguments
///
/// * `env` - AST environment division.
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn extract_picture_context(
    env: &EnvironmentDivision,
    interner: &SymbolInterner,
) -> PictureContext {
    PictureContext::from_special_names(&env.configuration.special_names, interner)
}

/// Registers all paragraphs and sections in `proc_div` into `symtab` in exact sequential `ProcedureId` order,
///
/// returning a parallel `Vec<ProcedureId>` mapping each `ProcedureId` to its `PERFORM`-expanded end procedure
/// (`section_end` when naming a `SECTION`, or `id` itself when naming a `Paragraph`).
///
/// # Arguments
///
/// * `proc_div` - AST procedure division.
/// * `scope` - Owning scope.
/// * `symtab` - Symbol table.
pub(super) fn register_procedures(
    proc_div: &ProcedureDivision,
    scope: ScopeId,
    symtab: &mut SymbolTable,
) -> Vec<ProcedureId> {
    let mut section_ends = Vec::new();
    symtab.scope_mut(scope).into_iter().for_each(|sc| {
        let mut pid = 0_u32;
        for para in &proc_div.paragraphs {
            let id = ProcedureId::new(pid);
            sc.procedures.push(ProcedureEntry {
                id,
                name: para.name,
                section: None,
            });
            section_ends.push(id);
            pid += 1;
        }
        for sec in &proc_div.sections {
            let sec_id = ProcedureId::new(pid);
            let para_cnt = u32::try_from(sec.paragraphs.len()).unwrap_or(0);
            let sec_end = ProcedureId::new(pid + para_cnt);
            sc.procedures.push(ProcedureEntry {
                id: sec_id,
                name: sec.name,
                section: None,
            });
            section_ends.push(sec_end);
            pid += 1;
            for para in &sec.paragraphs {
                let id = ProcedureId::new(pid);
                sc.procedures.push(ProcedureEntry {
                    id,
                    name: para.name,
                    section: Some(sec.name),
                });
                section_ends.push(id);
                pid += 1;
            }
        }
        for decl in &proc_div.declaratives {
            let decl_id = ProcedureId::new(pid);
            let para_cnt = u32::try_from(decl.paragraphs.len()).unwrap_or(0);
            let decl_end = ProcedureId::new(pid + para_cnt);
            sc.procedures.push(ProcedureEntry {
                id: decl_id,
                name: decl.name,
                section: None,
            });
            section_ends.push(decl_end);
            pid += 1;
            for para in &decl.paragraphs {
                let id = ProcedureId::new(pid);
                sc.procedures.push(ProcedureEntry {
                    id,
                    name: para.name,
                    section: Some(decl.name),
                });
                section_ends.push(id);
                pid += 1;
            }
        }
    });
    section_ends
}

/// Walks `parent` and `redefines` links to the primary `01`/`77` root [`DataItemId`].
///
/// # Arguments
///
/// * `id` - Starting [`DataItemId`].
/// * `items` - Unit [`HirDataItem`] arena.
#[must_use]
pub(super) fn primary_root_data_item_id(mut id: DataItemId, items: &[HirDataItem]) -> DataItemId {
    while let Some(next) = items
        .get(id.as_u32() as usize)
        .and_then(|it| it.parent.or(it.redefines))
    {
        id = next;
    }
    id
}

/// Emits `-Wlinkage` warnings for referenced primary `LINKAGE` roots not bound by `USING`, `RETURNING`, `BASED`, or `SET ADDRESS OF`.
///
/// # Arguments
///
/// * `proc_div` - Unit [`ProcedureDivision`].
/// * `lctx` - Active [`UnitLowerCtx`].
pub(super) fn emit_dangling_linkage_warnings(
    proc_div: &ProcedureDivision,
    lctx: &mut UnitLowerCtx<'_>,
) {
    let mut bound_roots: BTreeSet<SymbolId> = proc_div
        .header
        .using_params
        .iter()
        .map(|u| u.name)
        .chain(proc_div.header.chaining_params.iter().copied())
        .chain(proc_div.header.returning)
        .collect();
    let header_syms: Vec<SymbolId> = bound_roots.iter().copied().collect();
    for sym in header_syms {
        if let Some(ResolvedSymbol::DataItem(did)) =
            lctx.symtab.resolve_symbol_silent(lctx.scope, sym, &[])
        {
            lctx.bound_items.insert(did);
        }
    }
    for &bid in &lctx.bound_items {
        let rid = primary_root_data_item_id(bid, &lctx.layout.items);
        if let Some(nm) = lctx
            .layout
            .items
            .get(rid.as_u32() as usize)
            .and_then(|it| it.name)
        {
            bound_roots.insert(nm);
        }
    }
    let referenced_roots: BTreeSet<DataItemId> = lctx
        .referenced_items
        .iter()
        .map(|&id| primary_root_data_item_id(id, &lctx.layout.items))
        .collect();
    crate::typecheck::validate_referenced_dangling_linkage_items(
        &lctx.layout.items,
        &bound_roots,
        &BTreeSet::new(),
        &referenced_roots,
        lctx.interner,
        lctx.sink,
    );
}
