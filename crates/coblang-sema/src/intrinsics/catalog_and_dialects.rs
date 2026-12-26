//! Cohesive `catalog_and_dialects` submodule for `intrinsics`.

use super::ResolvedIntrinsicKind;
use super::arg_typecheck::{
    compute_intrinsic_return_type, dummy_fn_result, intrinsic_accepts_all_table,
    is_keyword_word_expr, lower_all_table_slice, validate_and_lower_fn_refmod,
    validate_formatted_datetime_args, validate_intrinsic_arg_category,
};
use crate::lower_hir::{UnitLowerCtx, lookup_constant_silent, lower_expr_with_cat, resolve_place};
use crate::symbols::ResolvedSymbol;
use coblang_common::{SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode};
use coblang_hir::{
    DataCategory, DynamicOdoPresence, ExceptionCheckMask, FloatBinaryWidth, FloatDecimalWidth,
    HirAlgebraicSpec, HirConstValue, HirDataItem, HirExpr, HirExtIntrinsic, HirFigurative,
    HirM12Arg, HirM12Callee, HirM12FunctionCall, HirPlace, HirType, NumericSignSpec, Signedness,
    TruncationPolicy,
};
use coblang_intrinsics::IntrinsicId;
use coblang_syntax::ast::{DataRef, DataRefModifier, Expr, RefModSpec, SubscriptItem, ValueAtom};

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
pub(super) fn lower_resolved_intrinsic(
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
pub(super) fn append_intrinsic_dialect_markers(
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
pub(super) fn effective_intrinsic_arity_for_dialect(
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
pub(super) fn effective_intrinsic_arity(intr_kind: ResolvedIntrinsicKind) -> (usize, usize) {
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
pub(super) fn lower_single_intrinsic_arg(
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
pub(super) fn try_lower_raw_storage_or_alphabet_arg(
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
pub(super) fn try_extract_intrinsic_keyword(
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
pub(super) fn lower_algebraic_probe_arg(
    orig_fn: &str,
    expr: &Expr,
    ctx: &mut UnitLowerCtx<'_>,
) -> HirM12Arg {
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
pub(super) fn extract_numeric_algebraic_spec(ty: &HirType) -> Option<(u16, i16, Signedness)> {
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
pub(super) fn lower_length_target_arg(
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
pub(super) fn try_build_ibm_odo_length_probe(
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
pub(super) fn try_build_odo_group_length_probe(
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
