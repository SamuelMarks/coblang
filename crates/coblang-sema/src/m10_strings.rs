//! Semantic validation and canonical HIR lowering for Milestone M10 (`STRING`, `UNSTRING`,
//! `INSPECT`, `TRANSFORM`, `ACCEPT`, and `DISPLAY ... UPON ENVIRONMENT-*`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use coblang_common::{Dialect, SourceSpan};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DialectConfig, InternalCharsetMode, SymbolInterner,
};
use coblang_hir::{
    DataCategory, HirAcceptSourceKind, HirAcceptSpec, HirAcceptTarget, HirAlphabetTable, HirBinOp,
    HirConstValue, HirDecimalSign, HirExpr, HirFigurative, HirInspectAction, HirInspectConvertSpec,
    HirInspectQualifier, HirInspectReplaceClause, HirInspectSpec, HirInspectTallyClause,
    HirInspectWindow, HirPlace, HirStmt, HirStringDelim, HirStringSpec, HirType, HirUnstringMode,
    HirUnstringSpec, HirUnstringTargetSpec, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    AcceptSource, BoundSide, DataRef, DataRefModifier, DuplicateMatchMode, EventHandlers, Expr,
    InspectBound, InspectOperation, InspectQualifier, StringSourceGroup, UnstringDelimiter,
    UnstringTarget,
};

use crate::lower_hir::{
    UnitLowerCtx, lower_event_handlers, lower_expr_with_cat, push_high_op, resolve_place,
};

/// Borrowed AST components of an `UNSTRING` statement.
pub(crate) struct UnstringStmtParts<'a> {
    /// Source character item.
    pub(crate) source: &'a DataRef,
    /// `DELIMITED BY` list.
    pub(crate) delimiters: &'a [UnstringDelimiter],
    /// `INTO` target triplets.
    pub(crate) targets: &'a [UnstringTarget],
    /// Optional `WITH POINTER` target.
    pub(crate) pointer: Option<&'a DataRef>,
    /// Optional `TALLYING IN` target.
    pub(crate) tallying: Option<&'a DataRef>,
    /// `ON OVERFLOW` / `NOT ON OVERFLOW` handlers.
    pub(crate) handlers: &'a EventHandlers,
    /// Statement span.
    pub(crate) span: SourceSpan,
}

/// Validates and lowers an `ACCEPT` statement into [`HirStmt::Accept`] (or `HighLevelOp("ACCEPT")` for M19 `SCREEN`).
///
/// # Arguments
///
/// * `target` - Receiving `DataRef` (or bare `OMITTED`).
/// * `source` - AST [`AcceptSource`].
/// * `handlers` - `ON EXCEPTION` / `NOT ON EXCEPTION` handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_accept_stmt(
    target: &DataRef,
    source: &AcceptSource,
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let is_omitted = target.modifier == DataRefModifier::Plain
        && target.name.qualifiers.is_empty()
        && target.subscripts.is_empty()
        && target.refmod.is_none()
        && ctx
            .interner
            .resolve_canonical(target.name.base)
            .unwrap_or("")
            == "OMITTED";

    let hir_target = if is_omitted {
        HirAcceptTarget::Omitted
    } else {
        let Some(pl) = resolve_place(target, ctx) else {
            let _ignored = lower_event_handlers(handlers, ctx);
            return;
        };
        HirAcceptTarget::Place(pl)
    };

    if let AcceptSource::InputDevice(Some(dev_sym)) = source {
        crate::special_names_hir::validate_accept_display_device(
            *dev_sym,
            crate::special_names_hir::DeviceIoDirection::AcceptInput,
            span,
            crate::special_names_hir::SpecialNamesCheckEnv {
                scope: ctx.scope,
                symtab: ctx.symtab,
                dialect: ctx.dialect,
                interner: ctx.interner,
            },
            ctx.sink,
        );
    }

    let (on_exception, not_on_exception) = lower_event_handlers(handlers, ctx);
    if let AcceptSource::EnvironmentVar(env_expr) = source {
        let (env_hir, _) = lower_expr_with_cat(env_expr, ctx);
        out.push(HirStmt::DisplayEnv {
            operands: vec![env_hir],
            target: coblang_hir::HirEnvTargetKind::EnvironmentName,
            span,
        });
        if on_exception.is_empty()
            && let HirAcceptTarget::Place(ref pl) = hir_target
            && pl.effective_ty.category() != DataCategory::Numeric
        {
            out.push(HirStmt::Move {
                src: HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Space),
                    span,
                },
                dst: pl.clone(),
                span,
            });
        }
    } else if let AcceptSource::ArgumentAt(idx_expr) = source {
        let (idx_hir, _) = lower_expr_with_cat(idx_expr, ctx);
        out.push(HirStmt::DisplayEnv {
            operands: vec![idx_hir],
            target: coblang_hir::HirEnvTargetKind::ArgumentNumber,
            span,
        });
        if on_exception.is_empty()
            && let HirAcceptTarget::Place(ref pl) = hir_target
            && pl.effective_ty.category() != DataCategory::Numeric
        {
            out.push(HirStmt::Move {
                src: HirExpr::Const {
                    value: HirConstValue::Figurative(HirFigurative::Space),
                    span,
                },
                dst: pl.clone(),
                span,
            });
        }
    }
    let Some(src_kind) = resolve_accept_source(source, is_omitted, ctx) else {
        push_high_op("ACCEPT-SCREEN", span, out, ctx);
        return;
    };

    out.push(HirStmt::Accept(Box::new(HirAcceptSpec {
        target: hir_target,
        source: src_kind,
        on_exception,
        not_on_exception,
        span,
    })));
}

/// Maps AST [`AcceptSource`] to [`HirAcceptSourceKind`], returning `None` for M19 `SCREEN` forms.
///
/// # Arguments
///
/// * `source` - AST `ACCEPT` source clause.
/// * `is_omitted` - Whether the `ACCEPT` target is `OMITTED`.
/// * `ctx` - Unit lowering context.
#[must_use]
fn resolve_accept_source(
    source: &AcceptSource,
    is_omitted: bool,
    ctx: &UnitLowerCtx<'_>,
) -> Option<HirAcceptSourceKind> {
    resolve_accept_source_for_dialect(
        source,
        is_omitted,
        ctx.dialect.base_dialect,
        ctx.device_map,
        ctx.interner,
    )
}

/// Maps AST [`AcceptSource`] to [`HirAcceptSourceKind`] given explicit dialect and `SPECIAL-NAMES` device tables.
///
/// # Arguments
///
/// * `source` - AST `ACCEPT` source clause.
/// * `is_omitted` - Whether the `ACCEPT` target is `OMITTED`.
/// * `base_dialect` - Active base COBOL [`Dialect`].
/// * `device_map` - Declared `SPECIAL-NAMES` device mnemonics.
/// * `interner` - Symbol interner for canonical name lookup.
#[must_use]
fn resolve_accept_source_for_dialect(
    source: &AcceptSource,
    is_omitted: bool,
    base_dialect: Dialect,
    device_map: &[coblang_syntax::ast::DeviceMnemonicDecl],
    interner: &SymbolInterner,
) -> Option<HirAcceptSourceKind> {
    let is_acu = base_dialect == Dialect::Acu;
    match source {
        AcceptSource::Screen => is_omitted.then_some(HirAcceptSourceKind::ConsoleLine),
        AcceptSource::InputDevice(None) => Some(HirAcceptSourceKind::ConsoleLine),
        AcceptSource::InputDevice(Some(sym)) => {
            let resolved_sym = device_map
                .iter()
                .find(|d| d.mnemonic == *sym)
                .map_or(*sym, |d| d.system_device);
            let name = interner.resolve_canonical(resolved_sym).unwrap_or("");
            match_accept_source_keyword(name, is_acu).or(Some(HirAcceptSourceKind::ConsoleLine))
        }
        AcceptSource::SystemClock(sym) | AcceptSource::ProcessInfo(sym) => {
            let name = interner.resolve_canonical(*sym).unwrap_or("");
            match_accept_source_keyword(name, is_acu)
        }
        AcceptSource::EnvironmentVar(_) => Some(HirAcceptSourceKind::EnvironmentValue),
        AcceptSource::ArgumentAt(_) => Some(HirAcceptSourceKind::ArgumentValue),
    }
}

/// Maps a canonical `ACCEPT ... FROM <keyword>` string to [`HirAcceptSourceKind`].
///
/// # Arguments
///
/// * `kw` - Uppercase canonical source keyword.
/// * `is_acu` - Whether `-std=acu` microsecond `TIME` widening is active.
#[must_use]
fn match_accept_source_keyword(kw: &str, is_acu: bool) -> Option<HirAcceptSourceKind> {
    match kw {
        "DATE" => Some(HirAcceptSourceKind::DateYymmdd),
        "DATE YYYYMMDD" => Some(HirAcceptSourceKind::DateYyyymmdd),
        "DAY" => Some(HirAcceptSourceKind::DayYyddd),
        "DAY YYYYDDD" => Some(HirAcceptSourceKind::DayYyyyddd),
        "DAY-OF-WEEK" => Some(HirAcceptSourceKind::DayOfWeek),
        "TIME" => Some(if is_acu {
            HirAcceptSourceKind::TimeAcu12
        } else {
            HirAcceptSourceKind::TimeStandard8
        }),
        "MICROSECOND-TIME" => Some(HirAcceptSourceKind::MicrosecondTime12),
        "ARGUMENT-NUMBER" => Some(HirAcceptSourceKind::ArgumentNumber),
        "ARGUMENT-VALUE" => Some(HirAcceptSourceKind::ArgumentValue),
        "COMMAND-LINE" => Some(HirAcceptSourceKind::CommandLine),
        "ENVIRONMENT-NAME" => Some(HirAcceptSourceKind::EnvironmentName),
        "ENVIRONMENT-VALUE" => Some(HirAcceptSourceKind::EnvironmentValue),
        "SYSIN" | "STDIN" | "CONSOLE" | "KEYBOARD" => Some(HirAcceptSourceKind::ConsoleLine),
        _ => None,
    }
}

/// Validates and lowers a `STRING` statement into [`HirStmt::StringVerb`].
///
/// # Arguments
///
/// * `groups` - Source groups with `DELIMITED BY` specifications.
/// * `into` - Destination `INTO` reference.
/// * `pointer` - Optional `WITH POINTER` reference.
/// * `handlers` - `ON OVERFLOW` / `NOT ON OVERFLOW` handlers.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_string_stmt(
    groups: &[StringSourceGroup],
    into: &DataRef,
    pointer: Option<&DataRef>,
    handlers: &EventHandlers,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let mut pieces = Vec::new();
    for g in groups {
        let delim = g.delimiter.as_ref().map_or(HirStringDelim::Size, |d_ast| {
            let d_hir = lower_expr_with_cat(d_ast, ctx).0;
            check_display_usage_expr(&d_hir, "STRING", ctx);
            HirStringDelim::Pattern(d_hir)
        });
        for s_ast in &g.sources {
            let s_hir = lower_expr_with_cat(s_ast, ctx).0;
            check_display_usage_expr(&s_hir, "STRING", ctx);
            pieces.push((s_hir, delim.clone()));
        }
    }

    let into_opt = resolve_place(into, ctx);
    if let Some(ref into_pl) = into_opt {
        check_display_usage_type(&into_pl.effective_ty, "STRING", into.span, ctx);
    }
    let static_into_len = into_opt.as_ref().and_then(|pl| {
        into.refmod.is_none().then(|| {
            crate::m17_charset::refmod_max_positions(
                &pl.effective_ty,
                pl.effective_ty.static_byte_size(),
            )
            .max(1)
        })
    });

    let ptr_pl = if into_opt.is_some() {
        pointer.and_then(|p_ref| {
            let pl = resolve_place(p_ref, ctx)?;
            validate_int_counter_or_pointer(&pl, static_into_len, "POINTER", p_ref.span, ctx);
            Some(pl)
        })
    } else {
        None
    };
    let (on_overflow, not_on_overflow) = lower_event_handlers(handlers, ctx);

    if let Some(into_pl) = into_opt {
        out.push(HirStmt::StringVerb(Box::new(HirStringSpec {
            pieces,
            into: into_pl,
            pointer: ptr_pl,
            on_overflow,
            not_on_overflow,
            span,
        })));
    }
}

/// Validates and lowers an `UNSTRING` statement into [`HirStmt::Unstring`].
///
/// # Arguments
///
/// * `parts` - Borrowed [`UnstringStmtParts`].
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_unstring_stmt(
    parts: &UnstringStmtParts<'_>,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let src_opt = resolve_place(parts.source, ctx);
    if let Some(ref src_pl) = src_opt {
        check_display_usage_type(&src_pl.effective_ty, "UNSTRING", parts.source.span, ctx);
    }
    let static_src_len = src_opt.as_ref().and_then(|pl| {
        parts.source.refmod.is_none().then(|| {
            crate::m17_charset::refmod_max_positions(
                &pl.effective_ty,
                pl.effective_ty.static_byte_size(),
            )
            .max(1)
        })
    });

    let mut delimiters = Vec::with_capacity(parts.delimiters.len());
    for d in parts.delimiters {
        let mode = match d.all_occurrences {
            DuplicateMatchMode::Single => HirUnstringMode::Single,
            DuplicateMatchMode::AllRepeated => HirUnstringMode::AllRepeated,
        };
        let pat_hir = lower_expr_with_cat(&d.pattern, ctx).0;
        check_display_usage_expr(&pat_hir, "UNSTRING", ctx);
        delimiters.push((mode, pat_hir));
    }

    let mut targets = Vec::with_capacity(parts.targets.len());
    let mut all_into_ok = true;
    for t in parts.targets {
        let into_opt = resolve_place(&t.into, ctx);
        if into_opt.is_none() {
            all_into_ok = false;
        }
        let delim_in = t
            .delimiter_in
            .as_ref()
            .and_then(|dr| resolve_place(dr, ctx));
        let count_in = t.count_in.as_ref().and_then(|cr| {
            let pl = resolve_place(cr, ctx)?;
            validate_int_counter_or_pointer(&pl, None, "COUNT", cr.span, ctx);
            Some(pl)
        });
        if let Some(into) = into_opt {
            targets.push(HirUnstringTargetSpec {
                into,
                delimiter_in: delim_in,
                count_in,
            });
        }
    }

    let pointer = if all_into_ok {
        parts.pointer.and_then(|pr| {
            let pl = resolve_place(pr, ctx)?;
            validate_int_counter_or_pointer(&pl, static_src_len, "POINTER", pr.span, ctx);
            Some(pl)
        })
    } else {
        None
    };
    let tallying = parts.tallying.and_then(|tr| {
        let pl = resolve_place(tr, ctx)?;
        validate_int_counter_or_pointer(&pl, None, "TALLYING", tr.span, ctx);
        Some(pl)
    });
    let (on_overflow, not_on_overflow) = lower_event_handlers(parts.handlers, ctx);

    if let Some(source) = src_opt {
        out.push(HirStmt::Unstring(Box::new(HirUnstringSpec {
            source,
            delimiters,
            targets,
            pointer,
            tallying,
            on_overflow,
            not_on_overflow,
            span: parts.span,
        })));
    }
}

/// Emits `invalid target for TALLYING/REPLACING/CONVERTING` diagnostics on `operations` (`syn_misc/0081`).
///
/// # Arguments
///
/// * `operations` - Ordered `INSPECT` operations.
/// * `include_tallying` - Whether `TALLYING` is also rejected (e.g. non-field file connector target).
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
fn emit_invalid_inspect_target_diags(
    operations: &[InspectOperation],
    include_tallying: bool,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if include_tallying
        && operations
            .iter()
            .any(|op| matches!(op, InspectOperation::Tallying { .. }))
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("invalid target for TALLYING"),
        ));
    }
    if operations
        .iter()
        .any(|op| matches!(op, InspectOperation::Replacing { .. }))
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("invalid target for REPLACING"),
        ));
    }
    if operations
        .iter()
        .any(|op| matches!(op, InspectOperation::Converting { .. }))
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("invalid target for CONVERTING"),
        ));
    }
}

/// Resolves or materializes the [`HirPlace`] inspected by an `INSPECT` statement.
///
/// # Arguments
///
/// * `target` - Inspected field or expression.
/// * `operations` - Ordered `INSPECT` operations.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator for temporary `MOVE` staging.
/// * `ctx` - Unit lowering context.
fn resolve_inspect_target_place(
    target: &Expr,
    operations: &[InspectOperation],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) -> Option<HirPlace> {
    if let Expr::Data(dref) = target {
        let resolved = resolve_place(dref, ctx);
        if let Some(ref tpl) = resolved {
            check_display_usage_type(&tpl.effective_ty, "INSPECT", dref.span, ctx);
        } else {
            emit_invalid_inspect_target_diags(operations, true, span, ctx);
        }
        return resolved;
    }
    let has_replace = operations
        .iter()
        .any(|op| matches!(op, InspectOperation::Replacing { .. }));
    let has_convert = operations
        .iter()
        .any(|op| matches!(op, InspectOperation::Converting { .. }));
    emit_invalid_inspect_target_diags(operations, false, span, ctx);
    if has_replace || has_convert {
        return None;
    }
    let (src_hir, _cat) = lower_expr_with_cat(target, ctx);
    let byte_len = match &src_hir {
        HirExpr::M12Call(call) => call.return_ty.static_byte_size().max(1),
        HirExpr::Const {
            value: HirConstValue::Bytes(bytes),
            ..
        } => u32::try_from(bytes.len()).unwrap_or(1).max(1),
        HirExpr::Place(pl) => pl.effective_ty.static_byte_size().max(1),
        _ => 1,
    };
    let tmp_ty = HirType::Alphanumeric {
        byte_len,
        justified: coblang_hir::JustifiedSpec::Left,
    };
    let tmp_pl = crate::m8_flow::alloc_temp_place(tmp_ty, target.span(), ctx);
    out.push(HirStmt::Move {
        src: src_hir,
        dst: tmp_pl.clone(),
        span: target.span(),
    });
    Some(tmp_pl)
}

/// Lowers a COBOL `INSPECT` statement (`TALLYING`, `REPLACING`, and `CONVERTING` clauses) into [`HirStmt::Inspect`].
///
/// # Arguments
///
/// * `target` - Inspected target [`Expr`] (data item, file connector record, or intrinsic call).
/// * `operations` - Ordered [`InspectOperation`] clauses on the statement.
/// * `span` - Statement source span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Active [`UnitLowerCtx`].
pub(crate) fn lower_inspect_stmt(
    target: &Expr,
    operations: &[InspectOperation],
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let target_opt = resolve_inspect_target_place(target, operations, span, out, ctx);

    let mut counters: Vec<HirPlace> = Vec::new();
    let mut tallies: Vec<HirInspectTallyClause> = Vec::new();
    let mut replaces: Vec<HirInspectReplaceClause> = Vec::new();
    let mut converts: Vec<(HirExpr, HirExpr, HirInspectWindow)> = Vec::new();

    for op in operations {
        match op {
            InspectOperation::Tallying {
                counter,
                qualifier,
                pattern,
                bounds,
            } => lower_inspect_tally_clause(
                counter,
                *qualifier,
                pattern.as_ref(),
                bounds,
                &mut counters,
                &mut tallies,
                ctx,
            ),
            InspectOperation::Replacing {
                qualifier,
                pattern,
                by,
                bounds,
            } => {
                let pat_hir = pattern.as_ref().map(|p| lower_inspect_operand(p, ctx));
                let by_hir = lower_inspect_operand(by, ctx);
                if let Some(ref ph) = pat_hir {
                    validate_replacing_lengths(ph, &by_hir, span, ctx);
                }
                let window = lower_inspect_bounds(bounds, ctx);
                replaces.push(HirInspectReplaceClause {
                    qualifier: map_inspect_qualifier(*qualifier),
                    pattern: pat_hir,
                    by: by_hir,
                    window,
                });
            }
            InspectOperation::Converting { from, to, bounds } => {
                let from_hir = lower_inspect_operand(from, ctx);
                let to_hir = lower_inspect_operand(to, ctx);
                validate_converting_lengths(&from_hir, &to_hir, span, ctx);
                let window = lower_inspect_bounds(bounds, ctx);
                converts.push((from_hir, to_hir, window));
            }
        }
    }

    let Some(target_pl) = target_opt else {
        return;
    };
    if !tallies.is_empty() || !replaces.is_empty() {
        out.push(HirStmt::Inspect(Box::new(HirInspectSpec {
            target: target_pl.clone(),
            action: HirInspectAction::TallyAndReplace {
                counters,
                tallies,
                replaces,
            },
            span,
        })));
    }
    for (from, to, window) in converts {
        out.push(HirStmt::Inspect(Box::new(HirInspectSpec {
            target: target_pl.clone(),
            action: HirInspectAction::Converting(Box::new(HirInspectConvertSpec {
                from,
                to,
                window,
            })),
            span,
        })));
    }
}

/// Validates and lowers a single `INSPECT ... TALLYING` clause into `counters` and `tallies`.
///
/// # Arguments
///
/// * `counter` - Counter [`DataRef`] incremented by matches.
/// * `qualifier` - `CHARACTERS` / `ALL` / `LEADING` / `TRAILING` [`InspectQualifier`].
/// * `pattern` - Optional pattern [`Expr`] (`None` for `CHARACTERS`).
/// * `bounds` - `BEFORE`/`AFTER INITIAL` [`InspectBound`] window clauses.
/// * `counters` - Deduplicated counter [`HirPlace`] list.
/// * `tallies` - Lowered [`HirInspectTallyClause`] accumulator.
/// * `ctx` - Active [`UnitLowerCtx`].
fn lower_inspect_tally_clause(
    counter: &DataRef,
    qualifier: InspectQualifier,
    pattern: Option<&Expr>,
    bounds: &[InspectBound],
    counters: &mut Vec<HirPlace>,
    tallies: &mut Vec<HirInspectTallyClause>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if let Some(c_pl) = resolve_place(counter, ctx) {
        if !matches!(
            c_pl.effective_ty.category(),
            DataCategory::Numeric | DataCategory::Index
        ) {
            let lbl = ctx
                .interner
                .resolve_original(counter.name.base)
                .unwrap_or("counter");
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(counter.span),
                format!("'{lbl}' is not numeric"),
            ));
        }
        let pat_hir = pattern.map(|p| lower_inspect_operand(p, ctx));
        let window = lower_inspect_bounds(bounds, ctx);
        let c_idx = counters
            .iter()
            .position(|existing| existing == &c_pl)
            .unwrap_or_else(|| {
                let idx = counters.len();
                counters.push(c_pl);
                idx
            });
        tallies.push(HirInspectTallyClause {
            counter_idx: c_idx,
            qualifier: map_inspect_qualifier(qualifier),
            pattern: pat_hir,
            window,
        });
    } else {
        if let Some(p) = pattern {
            let _ignored = lower_inspect_operand(p, ctx);
        }
        let _ignored = lower_inspect_bounds(bounds, ctx);
    }
}

/// Evaluates a lowered [`HirExpr`] as a signed 128-bit integer when composed strictly of integer constants and `+`/`-`/`*`.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `interner` - Symbol interner.
#[must_use]
fn eval_signed_hir_int(expr: &HirExpr, interner: &SymbolInterner) -> Option<i128> {
    match expr {
        HirExpr::Const {
            value: HirConstValue::Decimal { text, scale, sign },
            ..
        } if scale.get() == 0 => {
            let mag = interner
                .resolve_original(*text)
                .ok()?
                .trim_start_matches(['+', '-'])
                .parse::<i128>()
                .ok()?;
            Some(if *sign == HirDecimalSign::Negative {
                -mag
            } else {
                mag
            })
        }
        HirExpr::Binary { op, lhs, rhs, .. } => {
            let l = eval_signed_hir_int(lhs, interner)?;
            let r = eval_signed_hir_int(rhs, interner)?;
            match op {
                HirBinOp::Add => l.checked_add(r),
                HirBinOp::Sub => l.checked_sub(r),
                HirBinOp::Mul => l.checked_mul(r),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Evaluates a lowered [`HirExpr`] as a `u32` byte length when composed strictly of integer constants and `+`/`-`/`*`.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `interner` - Symbol interner.
#[must_use]
fn eval_const_hir_int(expr: &HirExpr, interner: &SymbolInterner) -> Option<u32> {
    eval_signed_hir_int(expr, interner).and_then(|v| u32::try_from(v).ok())
}

/// Validates that `INSPECT ... REPLACING pat BY by` operands have compatible static character lengths (`syn_misc/0015`).
///
/// # Arguments
///
/// * `pat_hir` - Lowered `REPLACING` pattern expression.
/// * `by_hir` - Lowered `BY` replacement expression.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
fn validate_replacing_lengths(
    pat_hir: &HirExpr,
    by_hir: &HirExpr,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let pat_len = static_inspect_source_len(pat_hir, ctx.interner);
    let by_len = static_inspect_operand_len(by_hir, ctx.interner);
    if let (Some(plen), Some(blen)) = (pat_len, by_len)
        && plen != blen
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("REPLACING operands incompatible"),
        ));
    }
}

/// Validates that `INSPECT ... CONVERTING from TO to` operands have equal character lengths when statically determinable.
///
/// # Arguments
///
/// * `from_hir` - Lowered `CONVERTING` source expression.
/// * `to_hir` - Lowered `TO` replacement expression.
/// * `span` - Statement span.
/// * `ctx` - Unit lowering context.
fn validate_converting_lengths(
    from_hir: &HirExpr,
    to_hir: &HirExpr,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    if let (Some(flen), Some(tlen)) = (
        static_inspect_source_len(from_hir, ctx.interner),
        static_inspect_operand_len(to_hir, ctx.interner),
    ) && flen != tlen
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("CONVERTING operands incompatible"),
        ));
    }
}

/// Computes the static character/byte length of an `INSPECT` source/pattern operand (treating figurative constants as 1 byte).
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
/// * `interner` - Symbol interner.
#[must_use]
fn static_inspect_source_len(expr: &HirExpr, interner: &SymbolInterner) -> Option<u32> {
    if matches!(
        expr,
        HirExpr::Const {
            value: HirConstValue::Figurative(_),
            ..
        }
    ) {
        return Some(1);
    }
    static_inspect_operand_len(expr, interner)
}

/// Computes the static character/byte length of a non-figurative `INSPECT` operand when statically known.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
/// * `interner` - Symbol interner.
#[must_use]
fn static_inspect_operand_len(expr: &HirExpr, interner: &SymbolInterner) -> Option<u32> {
    match expr {
        HirExpr::Const {
            value: HirConstValue::Bytes(raw),
            ..
        } => Some(u32::try_from(raw.len()).unwrap_or(u32::MAX)),
        HirExpr::Place(pl) => {
            if let Some(rm) = &pl.refmod {
                if let Some(len_e) = &rm.length {
                    return eval_const_hir_int(len_e, interner);
                }
                let _ignored = eval_const_hir_int(&rm.offset, interner)?;
            }
            Some(pl.effective_ty.static_byte_size())
        }
        _ => None,
    }
}

/// Validates and lowers `TRANSFORM target CHARACTERS FROM from TO to` into [`HirStmt::Inspect`].
///
/// # Arguments
///
/// * `target` - Transformed field reference.
/// * `from` - Source alphabet expression.
/// * `to` - Replacement alphabet expression.
/// * `span` - Statement span.
/// * `out` - Output [`HirStmt`] accumulator.
/// * `ctx` - Unit lowering context.
pub(crate) fn lower_transform_stmt(
    target: &DataRef,
    from: &Expr,
    to: &Expr,
    span: SourceSpan,
    out: &mut Vec<HirStmt>,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let target_opt = resolve_place(target, ctx);
    if let Some(ref tpl) = target_opt {
        check_display_usage_type(&tpl.effective_ty, "TRANSFORM", target.span, ctx);
    }
    let from_hir = lower_inspect_operand(from, ctx);
    let to_hir = lower_inspect_operand(to, ctx);
    if let Some(target_pl) = target_opt {
        out.push(HirStmt::Inspect(Box::new(HirInspectSpec {
            target: target_pl,
            action: HirInspectAction::Converting(Box::new(HirInspectConvertSpec {
                from: from_hir,
                to: to_hir,
                window: HirInspectWindow::default(),
            })),
            span,
        })));
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            String::from("invalid target for TRANSFORM"),
        ));
    }
}

/// Lowers an `INSPECT`/`TRANSFORM` operand, resolving bare `SPECIAL-NAMES. ALPHABET` names to byte literals.
///
/// # Arguments
///
/// * `expr` - AST operand expression.
/// * `ctx` - Unit lowering context.
fn lower_inspect_operand(expr: &Expr, ctx: &mut UnitLowerCtx<'_>) -> HirExpr {
    if let Expr::Literal { atom, span } = expr
        && let Some(sym) = match atom {
            coblang_syntax::ast::ValueAtom::Integer(s)
            | coblang_syntax::ast::ValueAtom::Float(s) => Some(*s),
            coblang_syntax::ast::ValueAtom::Decimal { digits, .. } => Some(*digits),
            _ => None,
        }
    {
        let lit_txt = ctx.interner.resolve_original(sym).unwrap_or("literal");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(*span),
            format!("{lit_txt} is not an alphanumeric literal"),
        ));
        return HirExpr::Const {
            value: HirConstValue::Bytes(vec![b' ']),
            span: *span,
        };
    }
    if let Expr::Data(dref) = expr
        && dref.modifier == DataRefModifier::Plain
        && dref.name.qualifiers.is_empty()
        && dref.subscripts.is_empty()
        && dref.refmod.is_none()
        && let Some(alpha) = ctx.alphabets.iter().find(|a| a.name == dref.name.base)
    {
        return HirExpr::Const {
            value: HirConstValue::Bytes(alphabet_converting_bytes(alpha, ctx.dialect)),
            span: dref.span,
        };
    }
    let hir = lower_expr_with_cat(expr, ctx).0;
    check_display_usage_expr(&hir, "INSPECT", ctx);
    hir
}

/// Materializes the 256-byte translation string for a `SPECIAL-NAMES. ALPHABET` operand in
/// `INSPECT ... CONVERTING` or `TRANSFORM`.
///
/// Built-in cross-charset alphabets (`ALPHABET ... IS EBCDIC` under ASCII storage, or
/// `ALPHABET ... IS STANDARD-1`/`STANDARD-2` under EBCDIC storage) store the direct codepage
/// translation table in `alpha.ranks` (`table[native_byte] = foreign_byte`) so `CONVERTING BETA TO ALPHA`
/// and `CONVERTING ALPHA TO BETA` translate cleanly between codepages. Custom collation alphabets invert
/// `rank -> first_native_byte` in ordinal order.
///
/// # Arguments
///
/// * `alpha` - Resolved [`HirAlphabetTable`].
/// * `dialect` - Active [`DialectConfig`].
#[must_use]
pub(crate) fn alphabet_converting_bytes(
    alpha: &HirAlphabetTable,
    dialect: &DialectConfig,
) -> Vec<u8> {
    let cross_table: &[u8; 256] = match dialect.internal_charset {
        InternalCharsetMode::Ascii => &dialect.ebcdic_tables.ascii_to_ebcdic,
        InternalCharsetMode::Ebcdic => &dialect.ebcdic_tables.ebcdic_to_ascii,
    };
    if alpha.ranks.as_slice() == cross_table.as_slice() {
        return alpha.ranks.clone();
    }
    let mut chars = [0_u8; 256];
    let mut seen = [false; 256];
    for (byte_val, &rank) in alpha.ranks.iter().enumerate() {
        let idx = usize::from(rank);
        for (flag, slot) in seen
            .iter_mut()
            .skip(idx)
            .take(1)
            .zip(chars.iter_mut().skip(idx).take(1))
        {
            if !*flag {
                *flag = true;
                *slot = u8::try_from(byte_val).unwrap_or(0);
            }
        }
    }
    chars.to_vec()
}

/// Lowers `BEFORE`/`AFTER` bounds on an `INSPECT` clause into [`HirInspectWindow`].
///
/// # Arguments
///
/// * `bounds` - AST [`InspectBound`] slice.
/// * `ctx` - Unit lowering context.
fn lower_inspect_bounds(bounds: &[InspectBound], ctx: &mut UnitLowerCtx<'_>) -> HirInspectWindow {
    let mut win = HirInspectWindow::default();
    for b in bounds {
        let pat = lower_inspect_operand(&b.pattern, ctx);
        match b.side {
            BoundSide::After => win.after = Some(pat),
            BoundSide::Before => win.before = Some(pat),
        }
    }
    win
}

/// Maps AST [`InspectQualifier`] to [`HirInspectQualifier`].
///
/// # Arguments
///
/// * `q` - AST qualifier.
#[must_use]
const fn map_inspect_qualifier(q: InspectQualifier) -> HirInspectQualifier {
    match q {
        InspectQualifier::Characters => HirInspectQualifier::Characters,
        InspectQualifier::All => HirInspectQualifier::All,
        InspectQualifier::Leading => HirInspectQualifier::Leading,
        InspectQualifier::First => HirInspectQualifier::First,
        InspectQualifier::Trailing => HirInspectQualifier::Trailing,
    }
}

/// Emits a semantic error when `expr` is a direct `Place` whose `USAGE` is neither `DISPLAY` nor `NATIONAL`/`UTF-8`.
///
/// # Arguments
///
/// * `expr` - Lowered [`HirExpr`].
/// * `verb` - Enclosing verb name (`"STRING"`, `"UNSTRING"`, `"INSPECT"`).
/// * `ctx` - Unit lowering context.
fn check_display_usage_expr(expr: &HirExpr, verb: &'static str, ctx: &mut UnitLowerCtx<'_>) {
    if let HirExpr::Place(pl) = expr {
        check_display_usage_type(&pl.effective_ty, verb, pl.span, ctx);
    }
}

/// Emits `E0008TypeMismatch` if `ty` is non-display (`BINARY`, `PACKED-DECIMAL`, `FLOAT`, `POINTER`, `INDEX`, `BIT`).
///
/// # Arguments
///
/// * `ty` - Inspected [`HirType`].
/// * `verb` - Enclosing verb name.
/// * `span` - Operand span.
/// * `ctx` - Unit lowering context.
fn check_display_usage_type(
    ty: &HirType,
    verb: &'static str,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let is_valid_display = matches!(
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
    if !is_valid_display {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("{verb} item must be USAGE DISPLAY or NATIONAL"),
        ));
    }
}

/// Validates that `pl` is an elementary unscaled integer (and optionally large enough for `size + 1` in `POINTER`).
///
/// # Arguments
///
/// * `pl` - Resolved [`HirPlace`].
/// * `target_size_opt` - Optional static character size of `INTO`/source (`POINTER` requires capacity `>= size + 1`).
/// * `clause_label` - `"POINTER"`, `"COUNT"`, or `"TALLYING"`.
/// * `span` - Clause span.
/// * `ctx` - Unit lowering context.
fn validate_int_counter_or_pointer(
    pl: &HirPlace,
    target_size_opt: Option<u32>,
    clause_label: &'static str,
    span: SourceSpan,
    ctx: &mut UnitLowerCtx<'_>,
) {
    let max_val_opt: Option<u128> = match &pl.effective_ty {
        HirType::ZonedDecimal { digits, scale, .. }
        | HirType::PackedDecimal { digits, scale, .. }
            if scale.get() == 0 =>
        {
            Some(pow10_minus_one(digits.get()))
        }
        HirType::BinaryInt {
            byte_width,
            digits,
            scale,
            sign,
            trunc,
            ..
        } if scale.get() == 0 => Some(match trunc {
            TruncationPolicy::TruncateToPic => pow10_minus_one(digits.get()),
            TruncationPolicy::FullBinaryRange | TruncationPolicy::BinaryNoTrunc => {
                let bits = u32::from(*byte_width) * 8 - u32::from(*sign == Signedness::Signed);
                if bits >= 127 {
                    u128::MAX
                } else {
                    (1_u128 << bits) - 1
                }
            }
        }),
        HirType::Index => Some(u128::from(u64::MAX)),
        _ => None,
    };

    let Some(max_val) = max_val_opt else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("{clause_label} item must be an elementary unscaled integer"),
        ));
        return;
    };

    if let Some(sz) = target_size_opt {
        let required = u128::from(sz) + 1;
        if max_val < required {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0008TypeMismatch,
                Some(span),
                format!("{clause_label} item is too small to contain {required}"),
            ));
        }
    }
}

/// Computes $10^d - 1$ (`u128::MAX` when $d \ge 38$).
///
/// # Arguments
///
/// * `digits` - Decimal digit count (`1..=38`).
#[must_use]
const fn pow10_minus_one(digits: u8) -> u128 {
    if digits >= 38 {
        return u128::MAX;
    }
    10_u128.pow(digits as u32) - 1
}

/// Unit tests exercising all semantic validation and lowering branches in `m10_strings`.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use coblang_common::{
        ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, ScaleFactor,
        SourceFormat, SourceSpan, SymbolId,
    };
    use coblang_diag::{
        DiagnosticSink, DialectConfig, InternalCharsetMode, SourceMap, SymbolInterner,
        WarningPolicy,
    };
    use coblang_hir::{
        ExceptionCheckMask, HirAlphabetTable, HirBinOp, HirConstValue, HirDecimalSign, HirExpr,
        HirPlace, HirRefMod, HirType, JustifiedSpec,
    };
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_syntax::parse_preprocessed_unit;

    use super::{
        alphabet_converting_bytes, eval_const_hir_int, eval_signed_hir_int, pow10_minus_one,
        static_inspect_operand_len,
    };
    use crate::lower_compilation_group;

    /// Traps via division-by-zero if `cond` is `false`, avoiding std `assert!` macro branch expansion.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Patches synthetic `Stmt::Accept` forms across `OMITTED`, `Screen`, `AddressOf`, `InputDevice(None)`, and `ProcessInfo`.
    ///
    /// # Arguments
    ///
    /// * `idx` - Ordinal index of the statement being patched.
    /// * `stmt` - Mutable AST statement to rewrite when it is `Stmt::Accept`.
    /// * `omitted_sym` - Interned `"OMITTED"` symbol identifier.
    fn patch_accept_stmt(idx: usize, stmt: &mut coblang_syntax::ast::Stmt, omitted_sym: SymbolId) {
        if let coblang_syntax::ast::Stmt::Accept {
            target,
            source,
            screen_ext,
            ..
        } = stmt
        {
            *screen_ext = None;
            match idx {
                0 => {
                    target.name.base = omitted_sym;
                    *source = coblang_syntax::ast::AcceptSource::InputDevice(None);
                }
                1 => {
                    *source = coblang_syntax::ast::AcceptSource::Screen;
                }
                2 => {
                    target.modifier = coblang_syntax::ast::DataRefModifier::AddressOf;
                    *source = coblang_syntax::ast::AcceptSource::InputDevice(None);
                }
                _ => {
                    *source = coblang_syntax::ast::AcceptSource::ProcessInfo(omitted_sym);
                }
            }
        }
    }

    /// Lowers a free-format COBOL snippet through preprocess, parse, and sema.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-format COBOL source text.
    /// * `dcfg` - Active [`DialectConfig`].
    fn run_sema(src: &str, dcfg: &DialectConfig) -> DiagnosticSink {
        let mem = InMemoryCopybookResolver::new();
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &mem,
        };
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let omitted_sym = interner.intern("OMITTED").unwrap_or(SymbolId::new(0));
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
        let mut dummy_cont = coblang_syntax::ast::Stmt::Continue {
            after_seconds: None,
            span: SourceSpan::new(
                FileId::new(0),
                ByteOffset::ZERO,
                ByteLength::ZERO,
                ExpansionId::ROOT,
            ),
        };
        patch_accept_stmt(99, &mut dummy_cont, omitted_sym);
        let mut patched = 0_usize;
        let _ignored =
            preprocess_source_file("m10.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
                .ok()
                .and_then(|unit| {
                    parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink).ok()
                })
                .map(|mut group| {
                    for u in &mut group.units {
                        if let coblang_syntax::ast::CompilationUnit::Program(p) = u {
                            for st in p
                                .procedure
                                .initial_sentences
                                .iter_mut()
                                .flat_map(|s| s.statements.iter_mut())
                                .take(4)
                            {
                                patch_accept_stmt(patched, st, omitted_sym);
                                patched += 1;
                            }
                        }
                    }
                    lower_compilation_group(&group, dcfg, &mut interner, &mut sink)
                });
        must(patched == 4);
        sink
    }

    /// Verifies `eval_signed_hir_int` and `eval_const_hir_int` across signed literals and binary operations.
    #[test]
    fn m10_strings_const_eval_branches() {
        let mut interner = SymbolInterner::new();
        let s5 = interner.intern("5").unwrap_or(SymbolId::new(0));
        let s2 = interner.intern("2").unwrap_or(SymbolId::new(0));
        let s_bad = interner.intern("abc").unwrap_or(SymbolId::new(0));
        let sp = SourceSpan::new(
            FileId::new(0),
            ByteOffset::ZERO,
            ByteLength::ZERO,
            ExpansionId::ROOT,
        );
        let c5 = HirExpr::Const {
            value: HirConstValue::Decimal {
                text: s5,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::Positive,
            },
            span: sp,
        };
        let c_neg2 = HirExpr::Const {
            value: HirConstValue::Decimal {
                text: s2,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::Negative,
            },
            span: sp,
        };
        let c_frac = HirExpr::Const {
            value: HirConstValue::Decimal {
                text: s5,
                scale: ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO),
                sign: HirDecimalSign::Positive,
            },
            span: sp,
        };
        let c_bad = HirExpr::Const {
            value: HirConstValue::Decimal {
                text: s_bad,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::Positive,
            },
            span: sp,
        };
        let c_unmapped = HirExpr::Const {
            value: HirConstValue::Decimal {
                text: SymbolId::new(999),
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::Positive,
            },
            span: sp,
        };

        must(eval_signed_hir_int(&c_neg2, &interner) == Some(-2));
        must(eval_signed_hir_int(&c_frac, &interner).is_none());
        must(eval_signed_hir_int(&c_bad, &interner).is_none());
        must(eval_signed_hir_int(&c_unmapped, &interner).is_none());
        must(eval_const_hir_int(&c_neg2, &interner).is_none());

        for (op, expected) in [
            (HirBinOp::Add, Some(3)),
            (HirBinOp::Sub, Some(7)),
            (HirBinOp::Mul, Some(-10)),
            (HirBinOp::Div, None),
        ] {
            let bin = HirExpr::Binary {
                op,
                lhs: Box::new(c5.clone()),
                rhs: Box::new(c_neg2.clone()),
                span: sp,
            };
            must(eval_signed_hir_int(&bin, &interner) == expected);
        }
        let bad_lhs = HirExpr::Binary {
            op: HirBinOp::Add,
            lhs: Box::new(c_frac.clone()),
            rhs: Box::new(c5.clone()),
            span: sp,
        };
        must(eval_signed_hir_int(&bad_lhs, &interner).is_none());
        let bad_rhs = HirExpr::Binary {
            op: HirBinOp::Add,
            lhs: Box::new(c5),
            rhs: Box::new(c_frac),
            span: sp,
        };
        must(eval_signed_hir_int(&bad_rhs, &interner).is_none());
    }

    /// Verifies `static_inspect_operand_len` across plain, explicit, and omitted-length `HirRefMod` places.
    #[test]
    fn m10_strings_static_inspect_refmod_len_branches() {
        let mut interner = SymbolInterner::new();
        let s5 = interner.intern("5").unwrap_or(SymbolId::new(0));
        let sp = SourceSpan::new(
            FileId::new(0),
            ByteOffset::ZERO,
            ByteLength::ZERO,
            ExpansionId::ROOT,
        );
        let ty = HirType::Alphanumeric {
            byte_len: 10,
            justified: JustifiedSpec::Left,
        };
        let c5 = HirExpr::Const {
            value: HirConstValue::Decimal {
                text: s5,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::Positive,
            },
            span: sp,
        };
        let c_frac = HirExpr::Const {
            value: HirConstValue::Decimal {
                text: s5,
                scale: ScaleFactor::try_new(1).unwrap_or(ScaleFactor::ZERO),
                sign: HirDecimalSign::Positive,
            },
            span: sp,
        };
        let pl_plain = HirExpr::Place(HirPlace {
            item: DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: None,
            effective_ty: ty.clone(),
            check_mask: ExceptionCheckMask::default(),
            span: sp,
        });
        must(eval_signed_hir_int(&pl_plain, &interner).is_none());
        must(static_inspect_operand_len(&pl_plain, &interner) == Some(10));

        let pl_explicit = HirExpr::Place(HirPlace {
            item: DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: Some(HirRefMod {
                offset: Box::new(c5.clone()),
                length: Some(Box::new(c5.clone())),
            }),
            effective_ty: ty.clone(),
            check_mask: ExceptionCheckMask::default(),
            span: sp,
        });
        must(static_inspect_operand_len(&pl_explicit, &interner) == Some(5));

        let pl_omitted_const = HirExpr::Place(HirPlace {
            item: DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: Some(HirRefMod {
                offset: Box::new(c5),
                length: None,
            }),
            effective_ty: ty.clone(),
            check_mask: ExceptionCheckMask::default(),
            span: sp,
        });
        must(static_inspect_operand_len(&pl_omitted_const, &interner) == Some(10));

        let pl_omitted_dyn = HirExpr::Place(HirPlace {
            item: DataItemId::new(0),
            static_offset: ByteOffset::ZERO,
            subscripts: Vec::new(),
            refmod: Some(HirRefMod {
                offset: Box::new(c_frac),
                length: None,
            }),
            effective_ty: ty,
            check_mask: ExceptionCheckMask::default(),
            span: sp,
        });
        must(static_inspect_operand_len(&pl_omitted_dyn, &interner).is_none());
    }

    /// Verifies `alphabet_converting_bytes` cross-tables, custom `ALSO` duplicates, and `ACCEPT`/`INSPECT` lowering.
    #[test]
    fn m10_strings_alphabet_converting_and_accept_sema_branches() {
        let mut interner = SymbolInterner::new();
        let s5 = interner.intern("5").unwrap_or(SymbolId::new(0));
        let asc_cfg = DialectConfig::for_dialect(Dialect::Gnu);
        let mut eb_cfg = DialectConfig::for_dialect(Dialect::Gnu);
        eb_cfg.internal_charset = InternalCharsetMode::Ebcdic;
        let eb_cross = HirAlphabetTable {
            name: s5,
            ranks: asc_cfg.ebcdic_tables.ascii_to_ebcdic.to_vec(),
        };
        must(alphabet_converting_bytes(&eb_cross, &asc_cfg) == eb_cross.ranks);
        let asc_cross = HirAlphabetTable {
            name: s5,
            ranks: eb_cfg.ebcdic_tables.ebcdic_to_ascii.to_vec(),
        };
        must(alphabet_converting_bytes(&asc_cross, &eb_cfg) == asc_cross.ranks);

        let mut dup_ranks: Vec<u8> = (0_u8..=255_u8).collect();
        let _ignored = dup_ranks.get_mut(usize::from(b'B')).map(|s| *s = b'A');
        let custom_alpha = HirAlphabetTable {
            name: s5,
            ranks: dup_ranks,
        };
        let conv = alphabet_converting_bytes(&custom_alpha, &asc_cfg);
        must(conv.get(usize::from(b'A')).copied() == Some(b'A'));
        must(pow10_minus_one(38) == u128::MAX);
        must(
            super::resolve_accept_source_for_dialect(
                &coblang_syntax::ast::AcceptSource::Screen,
                true,
                Dialect::Gnu,
                &[],
                &interner,
            ) == Some(coblang_hir::HirAcceptSourceKind::ConsoleLine),
        );
        must(
            super::resolve_accept_source_for_dialect(
                &coblang_syntax::ast::AcceptSource::Screen,
                false,
                Dialect::Gnu,
                &[],
                &interner,
            )
            .is_none(),
        );

        let cob = "\
        IDENTIFICATION DIVISION.
        FUNCTION-ID. F10.
        DATA DIVISION.
        LINKAGE SECTION.
        01 R PIC 9.
        PROCEDURE DIVISION RETURNING R.
            MOVE 1 TO R
            GOBACK.
        END FUNCTION F10.

        IDENTIFICATION DIVISION.
        PROGRAM-ID. T10.
        DATA DIVISION.
        WORKING-STORAGE SECTION.
        01 GRP.
           05 X PIC X(8) VALUE 'ABCDEFGH'.
           05 TBL PIC X(4) OCCURS 2.
        PROCEDURE DIVISION.
            ACCEPT X.
            ACCEPT X.
            ACCEPT X.
            ACCEPT X.
            CONTINUE.
            ACCEPT X FROM ENVIRONMENT 'PATH'.
            ACCEPT X FROM ARGUMENT-VALUE(1).
            ACCEPT X FROM CONSOLE
                ON EXCEPTION CONTINUE
                NOT ON EXCEPTION CONTINUE
            END-ACCEPT.
            ACCEPT X FROM UNKNOWN-DEV.
            ACCEPT X OF GRP FROM DATE.
            ACCEPT TBL(1) FROM DAY.
            ACCEPT X(1:2) FROM TIME.
            ACCEPT UNDECLARED-TARGET FROM CONSOLE
                ON EXCEPTION CONTINUE
            END-ACCEPT.
            ACCEPT X FROM ENVIRONMENT-VALUE.
            ACCEPT X FROM ARGUMENT-VALUE.
            INSPECT X CONVERTING 'AB' TO 'CD'.
            INSPECT X CONVERTING 'AB' TO 'CDE'.
            INSPECT X CONVERTING 'AB' TO FUNCTION LOWER-CASE(X).
            STOP RUN.
        END PROGRAM T10.
        ";
        let sink = run_sema(cob, &asc_cfg);
        must(sink.error_count() >= 1);
        let acu_cfg = DialectConfig::for_dialect(Dialect::Acu);
        let _ignored = run_sema(cob, &acu_cfg);
    }
}
