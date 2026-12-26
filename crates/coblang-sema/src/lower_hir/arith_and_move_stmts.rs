//! Cohesive `arith_and_move_stmts` submodule for `lower_hir`.

use super::corresponding_and_init::reject_readonly_special_register_move_target;
use super::table_sort_and_misc::{
    lower_arith_operand_expr, lower_size_error, resolve_giving_targets,
};
use super::{
    LoweredMoveSource, UnitLowerCtx, is_arithmetic_osvs, lower_condition, lower_event_handlers,
    lower_expr_with_cat, lower_stmt_slice, resolve_place, run_in_dead_branch,
};
use crate::layout::SolvedDataLayout;
use crate::m8_flow::lower_set_actions;
use crate::symbols::{ResolvedSymbol, SymbolCandidate, SymbolTable};
use crate::typecheck::{
    DialectMoveCheckReq, MoveOverlapOperands, check_move_storage_overlap, eval_static_condition,
};
use coblang_common::{DataItemId, ScaleFactor, ScopeId, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, WarningGroup};
use coblang_hir::{
    DataCategory, ExceptionCheckMask, HirAdvancing, HirBinOp, HirConstValue, HirDataItem,
    HirDecimalSign, HirDisplayDevice, HirEnvTargetKind, HirExpr, HirFigurative, HirPlace,
    HirReturnMode, HirStmt,
};
use coblang_syntax::ast::{
    CallArg, Condition, DataRef, DisplayAdvancing, EventHandlers, Expr, GlobalVisibility,
    PerformControl, QualifiedName, RoundedTarget, SizeErrorHandlers, Stmt, StopKind, TruthValue,
    ValueAtom,
};

/// Routes `Stmt::SortTable` to file `SORT` diagnostics when `table` resolves to a file connector, or table `SORT` otherwise.
///
/// # Arguments
///
/// * `table` - Target [`DataRef`].
/// * `keys` - Parsed `(KeyOrder, Vec<DataRef>)` key clauses.
/// * `duplicates_in_order` - `WITH DUPLICATES IN ORDER` toggle.
/// * `collating_sequence` - Optional `COLLATING SEQUENCE` symbol.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_sort_table_or_file_fallback(
    table: &DataRef,
    keys: &[(coblang_syntax::ast::KeyOrder, Vec<DataRef>)],
    duplicates_in_order: TruthValue,
    collating_sequence: Option<SymbolId>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if table.name.qualifiers.is_empty()
        && table.subscripts.is_empty()
        && table.refmod.is_none()
        && matches!(
            ctx.symtab
                .resolve_symbol_silent(ctx.scope, table.name.base, &[]),
            Some(ResolvedSymbol::File(_))
        )
    {
        crate::m14_fileio::lower_sort_file_stmt(
            &crate::m14_fileio::SortFileParts {
                sd_file: table.name.base,
                keys,
                duplicates_in_order,
                collating_sequence,
                using_files: &[],
                input_proc: None,
                giving_files: &[],
                output_proc: None,
                span,
            },
            out,
            ctx,
        );
    } else {
        crate::m9_tables::lower_sort_table_stmt(table, keys, collating_sequence, span, out, ctx);
    }
}

/// Lowers `XML-GENERATE` and `XML-PARSE` high-level verbs.
///
/// # Arguments
///
/// * `stmt` - AST statement.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_pure_high_partition_d(
    stmt: &Stmt,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    match stmt {
        Stmt::XmlGenerate {
            destination,
            source,
            count_in,
            encoding,
            xml_declaration,
            attributes,
            namespace,
            namespace_prefix,
            name_mappings,
            type_mappings,
            suppress_clauses,
            handlers,
            end_span,
            span,
        } => crate::m20_xml_json_oo::lower_xml_generate_stmt(
            &crate::m20_xml_json_oo::XmlGenParts {
                destination,
                source,
                count_in: count_in.as_ref(),
                encoding: encoding.as_deref(),
                xml_declaration: *xml_declaration,
                attributes: *attributes,
                namespace: namespace.as_deref(),
                namespace_prefix: namespace_prefix.as_deref(),
                name_mappings,
                type_mappings,
                suppress_clauses,
                handlers,
                end_span: *end_span,
                span: *span,
            },
            out,
            ctx,
        ),
        Stmt::XmlParse {
            source,
            encoding,
            validating,
            validating_kind,
            processing_proc,
            handlers,
            span,
            ..
        } => crate::m20_xml_json_oo::lower_xml_parse_stmt(
            &crate::m20_xml_json_oo::XmlParseParts {
                source,
                encoding: encoding.as_ref(),
                validating: validating.as_ref(),
                validating_kind: *validating_kind,
                processing_proc,
                handlers,
                span: *span,
            },
            out,
            ctx,
        ),
        _ => {}
    }
}

/// Checks whether `item_id` corresponds to a `LINKAGE SECTION` `ANY LENGTH` parameter.
///
/// # Arguments
///
/// * `item_id` - Candidate [`DataItemId`].
/// * `ctx` - Unit lowering context.
#[must_use]
pub(super) fn is_any_length_linkage_item(item_id: DataItemId, ctx: &UnitLowerCtx<'_>) -> bool {
    use coblang_syntax::ast::{DataEntryName, LengthVariability};

    ctx.layout
        .items
        .get(item_id.as_u32() as usize)
        .and_then(|it| it.name)
        .is_some_and(|sym| {
            ctx.linkage_entries.iter().any(|e| {
                matches!(
                    e.flags.length_mode,
                    LengthVariability::AnyLength | LengthVariability::AnyNumeric
                ) && matches!(e.name, DataEntryName::Named(s) if s == sym)
            })
        })
}

/// Validates and emits a standard `MOVE` from `src_info` into a single destination `dst_ref`.
///
/// # Arguments
///
/// * `src_info` - Pre-lowered [`LoweredMoveSource`].
/// * `dst_ref` - Destination AST [`DataRef`].
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_single_move_target(
    src_info: &LoweredMoveSource<'_>,
    dst_ref: &DataRef,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let Some(mut dst_place) = resolve_place(dst_ref, ctx) else {
        return;
    };
    let dst_strong =
        crate::typecheck::resolve_item_strong_type(dst_place.item, &ctx.layout.items, ctx.interner);
    crate::typecheck::validate_strong_typedef_pair(
        src_info.src_strong,
        dst_strong.as_deref(),
        "MOVE",
        span,
        ctx.sink,
    );
    reject_readonly_special_register_move_target(dst_place.item, span, ctx);
    let dst_cat = dst_place.effective_ty.category();
    let dst_definition = ctx
        .layout
        .items
        .get(dst_place.item.as_u32() as usize)
        .and_then(|it| {
            let dname = it
                .name
                .and_then(|s| ctx.interner.resolve_original(s).ok())?;
            Some((it.span, dname, it.total_byte_size))
        });
    crate::typecheck::validate_dialect_move_semantics_with_dst(
        &DialectMoveCheckReq {
            src_expr: src_info.source,
            src_hir: src_info.src_hir,
            cats: (src_info.src_cat, dst_cat),
            dst_def: dst_definition,
        },
        Some(ctx.interner),
        ctx.dialect,
        span,
        ctx.sink,
    );
    let is_move_ibm = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::MoveIbm)
        == Some(&coblang_diag::FeatureDisposition::Ok);
    if is_move_ibm {
        dst_place.check_mask = dst_place.check_mask.union(ExceptionCheckMask::MOVE_IBM);
    } else {
        check_move_storage_overlap(
            &MoveOverlapOperands {
                src_expr: src_info.source,
                src_hir: src_info.src_hir,
                dst_ref,
                dst_place: &dst_place,
            },
            ctx.layout,
            Some((ctx.scope, ctx.symtab)),
            ctx.interner,
            ctx.dialect.constant_folding,
            span,
            ctx.sink,
        );
    }
    let dst_src = adapt_dialect_figurative_move(
        src_info.source,
        src_info.emit_src,
        dst_cat,
        &mut dst_place,
        span,
        ctx,
    );
    out.push(HirStmt::Move {
        src: dst_src,
        dst: dst_place,
        span,
    });
}

/// Applies Micro Focus `ZERO`-substitution, `-fno-move-non-numeric-lit-to-numeric-is-zero` / ACUCOBOL-GT raw-byte fill,
/// and `MOVE ALL '<digits>'` numeric tiling semantics (`run_misc/0144` & `0145`).
///
/// # Arguments
///
/// * `source` - AST source expression.
/// * `emit_src` - Lowered HIR source expression.
/// * `dst_cat` - Destination [`DataCategory`].
/// * `dst_place` - Mutable destination [`HirPlace`].
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
pub(super) fn adapt_dialect_figurative_move(
    source: &Expr,
    emit_src: &HirExpr,
    dst_cat: DataCategory,
    dst_place: &mut HirPlace,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirExpr {
    let base_dialect = ctx.dialect.base_dialect;
    let non_num_is_zero = ctx
        .dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::MoveNonNumericLitToNumericIsZero)
        != Some(&coblang_diag::FeatureDisposition::Error);
    if let HirExpr::Const {
        value: HirConstValue::Figurative(fig),
        ..
    } = emit_src
    {
        match fig {
            HirFigurative::Space
            | HirFigurative::LowValue
            | HirFigurative::HighValue
            | HirFigurative::Quote => {
                if base_dialect == coblang_common::Dialect::MicroFocus
                    && non_num_is_zero
                    && matches!(dst_cat, DataCategory::Numeric | DataCategory::NumericEdited)
                {
                    return HirExpr::Const {
                        value: HirConstValue::Figurative(HirFigurative::Zero),
                        span,
                    };
                }
                if (base_dialect == coblang_common::Dialect::Acu
                    || (base_dialect == coblang_common::Dialect::MicroFocus && !non_num_is_zero))
                    && dst_cat == DataCategory::Numeric
                {
                    let raw_len = dst_place.effective_ty.static_byte_size().max(1);
                    dst_place.effective_ty = coblang_hir::HirType::Alphanumeric {
                        byte_len: raw_len,
                        justified: coblang_hir::JustifiedSpec::Left,
                    };
                }
            }
            HirFigurative::All(pat) if dst_cat == DataCategory::Numeric && !pat.is_empty() => {
                if pat.iter().all(u8::is_ascii_digit) {
                    let target_digits = match &dst_place.effective_ty {
                        coblang_hir::HirType::ZonedDecimal { digits, scale, .. }
                        | coblang_hir::HirType::PackedDecimal { digits, scale, .. }
                        | coblang_hir::HirType::BinaryInt { digits, scale, .. } => {
                            if scale.get() == 0 {
                                usize::from(digits.get().max(1))
                            } else {
                                0_usize
                            }
                        }
                        // All remaining `DataCategory::Numeric` types are `FloatBinary` / `FloatDecimal`.
                        _ => 38_usize,
                    };
                    if target_digits > 0 {
                        let mut tiled = String::with_capacity(target_digits);
                        for i in 0..target_digits {
                            let b = pat.get(i % pat.len()).copied().unwrap_or(b'0');
                            tiled.push(char::from(b));
                        }
                        let sym = ctx.interner.intern(&tiled).unwrap_or(ctx.builtins.zero);
                        return HirExpr::Const {
                            value: HirConstValue::Decimal {
                                text: sym,
                                scale: ScaleFactor::ZERO,
                                sign: HirDecimalSign::UnsignedOrEmbedded,
                            },
                            span,
                        };
                    }
                } else if base_dialect == coblang_common::Dialect::Acu
                    || (base_dialect == coblang_common::Dialect::MicroFocus && !non_num_is_zero)
                {
                    let raw_len = dst_place.effective_ty.static_byte_size().max(1);
                    dst_place.effective_ty = coblang_hir::HirType::Alphanumeric {
                        byte_len: raw_len,
                        justified: coblang_hir::JustifiedSpec::Left,
                    };
                }
            }
            _ => {}
        }
    }
    if let Some(hp_octal) = try_adapt_hp_octal_move(source, dst_place, span, ctx) {
        return hp_octal;
    }
    emit_src.clone()
}

/// Coerces an HP COBOL `%octal` literal `MOVE` source to a decimal integer or NUL-padded byte buffer.
///
/// # Arguments
///
/// * `source` - Original AST source expression.
/// * `dst_place` - Destination [`HirPlace`].
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
pub(super) fn try_adapt_hp_octal_move(
    source: &Expr,
    dst_place: &HirPlace,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirExpr> {
    let Expr::Literal {
        atom:
            ValueAtom::String {
                bytes,
                prefix: coblang_syntax::StringPrefix::HpOctal,
            },
        ..
    } = source
    else {
        return None;
    };
    if matches!(
        dst_place.effective_ty,
        coblang_hir::HirType::BinaryInt { .. }
            | coblang_hir::HirType::PackedDecimal { .. }
            | coblang_hir::HirType::FloatBinary { .. }
            | coblang_hir::HirType::FloatDecimal { .. }
    ) {
        let num = crate::m17_charset::hp_octal_bytes_to_u128(bytes);
        let sym = ctx
            .interner
            .intern(&num.to_string())
            .unwrap_or(ctx.builtins.zero);
        return Some(HirExpr::Const {
            value: HirConstValue::Decimal {
                text: sym,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            },
            span,
        });
    }
    if matches!(
        dst_place.effective_ty,
        coblang_hir::HirType::Alphanumeric { .. } | coblang_hir::HirType::Group { .. }
    ) {
        let cap = dst_place
            .effective_ty
            .static_byte_size_for_target(ctx.dialect.pointer_width) as usize;
        let mut padded = bytes.clone();
        if padded.len() < cap {
            padded.resize(cap, 0x00);
        }
        return Some(HirExpr::Const {
            value: HirConstValue::Bytes(padded),
            span,
        });
    }
    None
}

/// Lowers `DISPLAY` statements.
///
/// # Arguments
///
/// * `operands` - Displayed operand expressions.
/// * `upon` - Optional `UPON` device/mnemonic symbol.
/// * `advancing` - Line advancing mode.
/// * `handlers` - Exception handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_display_stmt(
    operands: &[Expr],
    upon: Option<SymbolId>,
    advancing: DisplayAdvancing,
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut ops: Vec<HirExpr> = operands
        .iter()
        .map(|op| {
            let (e, cat) = lower_expr_with_cat(op, ctx);
            if cat == DataCategory::ObjectReference {
                crate::m20_xml_json_oo::emit_invalid_display_object_ref(op, ctx);
            }
            e
        })
        .collect();
    let stmt_end = span.start.as_u32().saturating_add(span.len.as_u32());
    if ops.len() == 1
        && advancing == DisplayAdvancing::AdvanceLine
        && upon.is_none()
        && handlers.on_event.is_empty()
        && handlers.not_on_event.is_empty()
        && ctx
            .turn_directives
            .iter()
            .any(|d| d.exception_names.iter().any(|n| n == "EC-BOUND-FATAL"))
        && let Some(HirExpr::Place(pl)) = ops.first_mut()
        && !pl.subscripts.is_empty()
        && stmt_end > pl.span.start.as_u32().saturating_add(pl.span.len.as_u32())
    {
        pl.span = SourceSpan::new(
            span.file_id,
            coblang_common::ByteOffset::new(stmt_end.saturating_sub(1)),
            coblang_common::ByteLength::new(1),
            span.expansion_id,
        );
    }
    let (on_exception, not_on_exception) = lower_event_handlers(handlers, ctx);
    let device = if let Some(dev_sym) = upon {
        crate::special_names_hir::validate_accept_display_device(
            dev_sym,
            crate::special_names_hir::DeviceIoDirection::DisplayOutput,
            span,
            crate::special_names_hir::SpecialNamesCheckEnv {
                scope: ctx.scope,
                symtab: ctx.symtab,
                dialect: ctx.dialect,
                interner: ctx.interner,
            },
            ctx.sink,
        );
        let resolved_sym = ctx
            .device_map
            .iter()
            .find(|d| d.mnemonic == dev_sym)
            .map_or(dev_sym, |d| d.system_device);
        let dev_name = ctx.interner.resolve_canonical(resolved_sym).unwrap_or("");
        if let Some(env_target) = match dev_name {
            "ENVIRONMENT-NAME" => Some(HirEnvTargetKind::EnvironmentName),
            "ENVIRONMENT-VALUE" => Some(HirEnvTargetKind::EnvironmentValue),
            "ARGUMENT-NUMBER" => Some(HirEnvTargetKind::ArgumentNumber),
            "COMMAND-LINE" => Some(HirEnvTargetKind::CommandLine),
            _ => None,
        } {
            out.push(HirStmt::DisplayEnv {
                operands: ops,
                target: env_target,
                span,
            });
            return;
        }
        match dev_name {
            "SYSERR" | "STDERR" => HirDisplayDevice::Stderr,
            "PRINTER" | "SYSLST" => HirDisplayDevice::Printer,
            "SYSPUNCH" | "SYSPCH" => HirDisplayDevice::Syspunch,
            _ => HirDisplayDevice::Stdout,
        }
    } else {
        HirDisplayDevice::Stdout
    };
    let hir_adv = match advancing {
        DisplayAdvancing::AdvanceLine => HirAdvancing::AdvanceLine,
        DisplayAdvancing::NoAdvancing => HirAdvancing::NoAdvancing,
    };
    if on_exception.is_empty() && not_on_exception.is_empty() {
        out.push(HirStmt::Display {
            operands: ops,
            device,
            advancing: hir_adv,
            span,
        });
    } else {
        out.push(HirStmt::DisplayGuarded {
            operands: ops,
            device,
            advancing: hir_adv,
            on_exception,
            not_on_exception,
            span,
        });
    }
}

/// Lowers `IF ... THEN ... ELSE ...` statements.
///
/// # Arguments
///
/// * `condition` - Guard condition.
/// * `then_body` - True branch statements.
/// * `else_body` - False branch statements.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_if_stmt(
    condition: &Condition,
    then_body: &[Stmt],
    else_body: &[Stmt],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let static_cond = eval_static_condition(
        condition,
        Some((ctx.scope, ctx.symtab)),
        ctx.interner,
        ctx.dialect.constant_folding,
    );
    crate::typecheck::validate_condition_diagnostics_with_folding(
        condition,
        (ctx.scope, ctx.symtab),
        &ctx.layout.items,
        &ctx.layout.conditions_88,
        ctx.dialect.constant_folding,
        ctx.interner,
        ctx.sink,
    );
    let cond = lower_condition(condition, ctx);
    let mut tb = Vec::new();
    let mut eb = Vec::new();
    if static_cond == Some(false) {
        run_in_dead_branch(ctx, |c| lower_stmt_slice(then_body, &mut tb, c));
    } else {
        lower_stmt_slice(then_body, &mut tb, ctx);
    }
    if static_cond == Some(true) {
        run_in_dead_branch(ctx, |c| lower_stmt_slice(else_body, &mut eb, c));
    } else {
        lower_stmt_slice(else_body, &mut eb, ctx);
    }
    out.push(HirStmt::If {
        cond,
        then_body: tb,
        else_body: eb,
        span,
    });
}

/// Enters a statically unreachable branch, returning `Some((diag_idx, prev_ignored))` when
/// error downgrading is enabled or `None` under `-fno-remove-unreachable`.
///
/// # Arguments
///
/// * `ctx` - Unit lowering context.
pub(super) fn enter_dead_branch(ctx: &UnitLowerCtx<'_>) -> Option<(usize, bool)> {
    if ctx.dialect.dead_code_policy == coblang_diag::DeadCodePolicy::RetainUnreachable {
        return None;
    }
    let diag_idx = ctx.sink.diagnostics().len();
    let is_werror = ctx
        .sink
        .warning_policy()
        .classify(WarningGroup::IgnoredError)
        == Some(coblang_common::DiagnosticSeverity::Error);
    let prev_ignored = ctx
        .symtab
        .set_in_ignored_branch(ctx.symtab.in_ignored_branch() || !is_werror);
    Some((diag_idx, prev_ignored))
}

/// Restores `symtab` ignored-branch state and downgrades diagnostics emitted since `saved`.
///
/// # Arguments
///
/// * `ctx` - Unit lowering context.
/// * `saved` - Saved `(diag_idx, prev_ignored)` state from [`enter_dead_branch`].
pub(super) fn leave_dead_branch(ctx: &mut UnitLowerCtx<'_>, saved: Option<(usize, bool)>) {
    if let Some((diag_idx, prev_ignored)) = saved {
        let _ignored = ctx.symtab.set_in_ignored_branch(prev_ignored);
        ctx.sink
            .downgrade_errors_since(diag_idx, WarningGroup::IgnoredError);
    }
}

/// Lowers inline `PERFORM ... END-PERFORM` loops.
///
/// # Arguments
///
/// * `control` - Loop control specification.
/// * `body` - Loop body statements.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_perform_inline(
    control: &PerformControl,
    body: &[Stmt],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    crate::m8_flow::emit_perform_inline_with_dead_check(control, body, span, out, ctx);
}

/// Lowers `GO TO` and `GO TO ... DEPENDING ON` statements.
///
/// # Arguments
///
/// * `targets` - Target procedure references.
/// * `depending_on` - Optional dispatch index expression.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_goto_stmt(
    targets: &[QualifiedName],
    depending_on: Option<&Expr>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let cur_sec = crate::m8_flow::current_section_symbol(ctx);
    let mut pids = Vec::with_capacity(targets.len());
    for t in targets {
        if let Some(pid) = ctx.symtab.resolve_procedure_in_section(
            crate::symbols::SectionProcedureLookup {
                scope: ctx.scope,
                name: t.base,
                section_qual: t.qualifiers.first().copied(),
                current_section: cur_sec,
                emit_goto_warnings: true,
                span: t.span,
            },
            ctx.interner,
            ctx.sink,
        ) {
            crate::m13_exceptions::validate_declarative_proc_ref(
                ctx.decl_region,
                crate::m13_exceptions::ProcRefTransferKind::GoToOrAlter,
                pid,
                t.base,
                ctx.normal_proc_cnt,
                t.span,
                ctx,
            );
            pids.push(pid);
        }
    }
    let dep = depending_on.map(|d| lower_expr_with_cat(d, ctx).0);
    out.push(HirStmt::Jump {
        targets: pids,
        depending_on: dep,
        span,
    });
}

/// Registers synthesized signed 32-bit `COMP-5` loop counters for flattened `PERFORM ... TIMES`
/// statements containing `ENTRY FOR GO TO` (`run_misc/0187`).
///
/// # Arguments
///
/// * `goto_counters` - `(SymbolId, SourceSpan)` list of synthesized loop counters.
/// * `scope` - Unit lexical [`ScopeId`].
/// * `layout` - Mutable [`SolvedDataLayout`].
/// * `symtab` - Mutable [`SymbolTable`].
pub(super) fn register_goto_counter_items(
    goto_counters: &[(SymbolId, SourceSpan)],
    scope: ScopeId,
    layout: &mut SolvedDataLayout,
    symtab: &mut SymbolTable,
) {
    let d9 = coblang_common::DigitCount::try_new(9).unwrap_or(coblang_common::DigitCount::ONE);
    for &(cnt_sym, sp) in goto_counters {
        let next_off = layout
            .items
            .iter()
            .filter(|it| {
                it.parent.is_none() && it.section == coblang_hir::HirStorageSection::WorkingStorage
            })
            .map(|it| it.byte_offset.as_u32().saturating_add(it.total_byte_size))
            .max()
            .unwrap_or(0);
        let new_id = DataItemId::new(u32::try_from(layout.items.len()).unwrap_or(0));
        layout.items.push(HirDataItem {
            id: new_id,
            scope,
            name: Some(cnt_sym),
            level: coblang_common::LevelNumber::Independent77,
            parent: None,
            children: Vec::new(),
            section: coblang_hir::HirStorageSection::WorkingStorage,
            ty: coblang_hir::HirType::BinaryInt {
                byte_width: 4,
                digits: d9,
                scale: ScaleFactor::ZERO,
                sign: coblang_hir::Signedness::Signed,
                endian: coblang_hir::BinaryEndianness::Native,
                trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
            },
            byte_offset: coblang_common::ByteOffset::new(next_off),
            total_byte_size: 4,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span: sp,
        });
        symtab.insert_symbol(
            scope,
            cnt_sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(new_id),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
}

/// Lowers `GO [TO] ENTRY name ... [DEPENDING ON expr]` statements (`run_misc/0187`).
///
/// # Arguments
///
/// * `targets` - Target `(entry_name_sym, span)` pairs.
/// * `depending_on` - Optional 1-based dispatch index expression.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_goto_entry_stmt(
    targets: &[(SymbolId, SourceSpan)],
    depending_on: Option<&Expr>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let cur_sec = crate::m8_flow::current_section_symbol(ctx);
    let mut pids = Vec::with_capacity(targets.len());
    for &(sym, t_sp) in targets {
        let raw = ctx.interner.resolve_original(sym).unwrap_or("").to_owned();
        let p_sym = ctx
            .interner
            .intern(&format!("__COBLANG_ALT_ENTRY_GOTO_{raw}"))
            .unwrap_or(sym);
        if let Some(pid) = ctx.symtab.resolve_procedure_in_section(
            crate::symbols::SectionProcedureLookup {
                scope: ctx.scope,
                name: p_sym,
                section_qual: None,
                current_section: cur_sec,
                emit_goto_warnings: true,
                span: t_sp,
            },
            ctx.interner,
            ctx.sink,
        ) {
            pids.push(pid);
        }
    }
    let dep = depending_on.map(|d| lower_expr_with_cat(d, ctx).0);
    out.push(HirStmt::Jump {
        targets: pids,
        depending_on: dep,
        span,
    });
}

/// Lowers `CALL` statements.
///
/// # Arguments
///
/// * `call_sig` - `(callee, args, returning)` tuple.
/// * `handlers` - `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_call_stmt(
    call_sig: (&Expr, &[CallArg], &coblang_syntax::ast::CallReturning),
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    crate::m11_pointers::lower_m11_call_stmt(call_sig, handlers, span, out, ctx);
}

/// Lowers `GOBACK` statements.
///
/// # Arguments
///
/// * `returning` - Optional returning expression.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_goback_stmt(
    returning: Option<&Expr>,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if returning.is_some()
        && !ctx.is_function_unit
        && ctx.dialect.disabled_registers.contains("RETURN-CODE")
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            String::from("RETURNING/GIVING not allowed for non-returning runtime elements"),
        ));
    }
    let code = returning.map(|r| lower_expr_with_cat(r, ctx).0);
    out.push(HirStmt::Return {
        mode: HirReturnMode::Goback,
        code,
        span,
    });
}

/// Lowers `STOP` statements.
///
/// # Arguments
///
/// * `kind` - `STOP RUN` vs `STOP literal`.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_stop_stmt(
    kind: &StopKind,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    crate::m09a_verbs::lower_stop_stmt_m09a(kind, span, out, ctx);
}

/// Validates and lowers `SET` statements.
///
/// # Arguments
///
/// * `actions` - `SET` sub-operations.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_set_stmt(
    actions: &[coblang_syntax::ast::SetAction],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    lower_set_actions(actions, span, out, ctx);
}

/// Counts binary arithmetic operators (`+`, `-`, `*`, `/`, `**`) inside `expr`.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
#[must_use]
pub(super) fn count_arith_binops(expr: &HirExpr) -> usize {
    match expr {
        HirExpr::Neg(inner) => count_arith_binops(inner),
        HirExpr::Binary {
            op: HirBinOp::Add | HirBinOp::Sub | HirBinOp::Mul | HirBinOp::Div | HirBinOp::Pow,
            lhs,
            rhs,
            ..
        } => 1 + count_arith_binops(lhs) + count_arith_binops(rhs),
        _ => 0,
    }
}

/// Emits the `-farithmetic-osvs` intermediate-precision diagnostic when `expr` contains 2+ arithmetic ops (`run_misc/0172, 0173`).
///
/// # Arguments
///
/// * `expr` - Lowered arithmetic [`HirExpr`].
/// * `span` - Diagnostic span.
/// * `ctx` - Unit lowering context.
pub(super) fn maybe_warn_osvs_arith_expr(
    expr: &HirExpr,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if is_arithmetic_osvs(ctx.dialect) && count_arith_binops(expr) >= 2 {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Others,
            Some(span),
            String::from("precision of result may change with arithmetic-osvs"),
        ));
    }
}

/// Lowers a `COMPUTE` statement.
///
/// # Arguments
///
/// * `targets` - Rounded destination list.
/// * `expr` - Right-hand arithmetic expression.
/// * `size_error` - Size error handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(super) fn lower_compute_stmt(
    targets: &[RoundedTarget],
    expr: &Expr,
    size_error: &SizeErrorHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let (e_hir, _) = lower_arith_operand_expr(expr, ctx);
    maybe_warn_osvs_arith_expr(&e_hir, span, ctx);
    let tlist = resolve_giving_targets(targets, ctx);
    let (on_se, not_se) = lower_size_error(size_error, ctx);
    out.push(HirStmt::AssignArith {
        targets: tlist,
        expr: e_hir,
        on_size_error: on_se,
        not_on_size_error: not_se,
        span,
    });
}
