//! Cohesive `arg_typecheck` submodule for `intrinsics`.

use super::ResolvedIntrinsicKind;
use super::catalog_and_dialects::extract_numeric_algebraic_spec;
use crate::lower_hir::{UnitLowerCtx, lookup_constant_silent, lower_expr_with_cat};
use crate::symbols::ResolvedSymbol;
use coblang_common::{DigitCount, ScaleFactor, SourceSpan};
use coblang_diag::{Diagnostic, DiagnosticCode, SymbolInterner, WarningGroup};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DataCategory, ExceptionCheckMask, HirConstValue,
    HirDataItem, HirExpr, HirExtIntrinsic, HirFigurative, HirM12Arg, HirPlace, HirRefMod,
    HirSliceBound, HirTableSlice, HirType, JustifiedSpec, NumericSignSpec, Signedness,
    TruncationPolicy,
};
use coblang_intrinsics::datetime::{
    ClockSnapshot, dt_formatted_current_date, dt_formatted_date, dt_formatted_datetime,
    dt_formatted_time,
};
use coblang_intrinsics::{IntrinsicId, IntrinsicReturnKind};
use coblang_syntax::ast::{
    DataRef, DataRefModifier, DecimalPointKind, Expr, RefModSpec, SubscriptItem, ValueAtom,
};

/// Returns `true` if `intr_kind` accepts `ALL` table-slice arguments per ISO 2023.
///
/// # Arguments
///
/// * `intr_kind` - Target intrinsic.
#[must_use]
pub(super) const fn intrinsic_accepts_all_table(intr_kind: ResolvedIntrinsicKind) -> bool {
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
pub(super) fn lower_all_table_slice(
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
pub(super) fn lower_resolved_all_table_slice(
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
pub(super) fn validate_intrinsic_arg_category(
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
pub(super) fn validate_formatted_datetime_args(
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
pub(super) fn is_valid_compile_time_datetime_format(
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
pub(super) fn extract_compile_time_string(expr: &Expr, ctx: &UnitLowerCtx<'_>) -> Option<String> {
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
pub(super) fn compute_intrinsic_return_type(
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
pub(super) fn compute_alphanumeric_intrinsic_return(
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
pub(super) const fn first_series_arg_category(args: &[HirM12Arg]) -> DataCategory {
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
pub(super) fn validate_and_lower_fn_refmod(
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
pub(super) fn is_keyword_word_expr(expr: &Expr, kw: &str, interner: &SymbolInterner) -> bool {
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
pub(super) const fn dummy_fn_result(span: SourceSpan) -> (HirExpr, DataCategory) {
    (
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            span,
        },
        DataCategory::Numeric,
    )
}
