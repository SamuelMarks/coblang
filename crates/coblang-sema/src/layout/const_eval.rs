//! Cohesive `const_eval` submodule for `layout`.

use super::era_rules::{
    build_qualifiers, check_national_atom_domain, check_numeric_edited_atom_domain,
    check_numeric_value_fit, check_range_ordering, is_unsigned_numeric,
};
use super::occurs_odo::{
    eval_const_int_expr, eval_const_length_of, eval_const_next_offset, eval_const_start_of,
    parse_truncated_i128, u32_to_hir_decimal,
};
use super::{
    AncestorFrame, ConstExprTok, EntryKind, OdoNesting, RedefinesNesting, SectionLayoutCtx,
    SolvedDataLayout, ValueClauseScope,
};
use crate::symbols::{ResolvedSymbol, SymbolCandidate};
use coblang_common::{DataItemId, Dialect, LevelNumber, ScaleFactor, SourceSpan, SymbolId};
use coblang_diag::{Diagnostic, DiagnosticCode, RelaxedSyntaxMode, WarningGroup};
use coblang_hir::{
    BlankZeroSpec, DataCategory, HirCondition88, HirConstValue, HirDecimalSign, HirOccursDim,
    HirStorageSection, HirType,
};
use coblang_syntax::ast::{
    DataEntry, DataEntryName, FigurativeValue, GlobalVisibility, ValueAtom, ValueClause,
};

/// Evaluates a multi-atom `ValueClause` expression for `78 VALUE` or `01 CONSTANT` (`syn_misc/0101, 0123`, `run_misc/0178, 0179`).
///
/// # Arguments
///
/// * `entry` - Constant [`DataEntry`].
/// * `vc` - Parsed [`ValueClause`].
/// * `const_orig` - Original-case constant name.
/// * `last_data_item` - Preceding data item in the active section.
/// * `stack` - Currently open [`AncestorFrame`] stack.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn eval_constant_value_clause(
    entry: &DataEntry,
    vc: &ValueClause,
    const_orig: &str,
    last_data_item: Option<DataItemId>,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<HirConstValue> {
    if let [single] = vc.values.as_slice() {
        if let ValueAtom::Identifier(sym) = single.low {
            let canon = ctx.interner.resolve_canonical(sym).unwrap_or("");
            if canon == "NEXT" {
                let off = eval_const_next_offset(const_orig, entry.span, last_data_item, out, ctx)?;
                return u32_to_hir_decimal(off, ctx.interner);
            }
        }
        return crate::m17_charset::atom_to_hir_const_m17(
            &single.low,
            ctx.scope,
            ctx.symtab,
            ctx.dialect,
        );
    }
    if let [first, second] = vc.values.as_slice()
        && let (ValueAtom::Identifier(kw), ValueAtom::Identifier(target_sym)) =
            (&first.low, &second.low)
    {
        let kw_canon = ctx.interner.resolve_canonical(*kw).unwrap_or("");
        if kw_canon == "START" {
            let off = eval_const_start_of(const_orig, *target_sym, entry.span, out, ctx)?;
            return u32_to_hir_decimal(off, ctx.interner);
        }
        if kw_canon == "FROM" {
            return crate::m17_charset::atom_to_hir_const_m17(
                &second.low,
                ctx.scope,
                ctx.symtab,
                ctx.dialect,
            );
        }
    }

    let toks =
        tokenize_constant_value_clause(entry, vc, const_orig, last_data_item, stack, out, ctx)?;

    if toks
        .iter()
        .any(|t| matches!(t, ConstExprTok::Concat | ConstExprTok::Bytes(_)))
    {
        let mut buf = Vec::new();
        for tok in &toks {
            match tok {
                ConstExprTok::Bytes(b) => buf.extend_from_slice(b),
                ConstExprTok::Concat | ConstExprTok::Sub => {}
                _ => return None,
            }
        }
        return Some(HirConstValue::Bytes(buf));
    }

    let mut pos = 0_usize;
    let is_78 = entry.level == LevelNumber::Constant78;
    let val = eval_const_int_expr(&toks, &mut pos, is_78)?;
    let is_acu_length_78 = ctx.dialect.base_dialect == Dialect::Acu
        && val >= 0
        && vc.values.first().is_some_and(|v| {
            matches!(
                v.low,
                ValueAtom::Identifier(s) if ctx.interner.resolve_canonical(s).ok() == Some("LENGTH")
            )
        });
    let abs_str = if is_acu_length_78 {
        format!("{:010}", val.unsigned_abs())
    } else {
        val.unsigned_abs().to_string()
    };
    let text = ctx.interner.intern(&abs_str).ok()?;
    let sign = if val < 0 {
        HirDecimalSign::Negative
    } else {
        HirDecimalSign::UnsignedOrEmbedded
    };
    Some(HirConstValue::Decimal {
        text,
        scale: ScaleFactor::ZERO,
        sign,
    })
}

/// Maps an arithmetic, concatenation, or parenthesis token string to [`ConstExprTok`].
///
/// # Arguments
///
/// * `canon` - Canonicalized uppercase token text.
pub(super) fn operator_const_expr_tok(canon: &str) -> Option<ConstExprTok> {
    match canon {
        "+" => Some(ConstExprTok::Add),
        "-" => Some(ConstExprTok::Sub),
        "*" => Some(ConstExprTok::Mul),
        "/" => Some(ConstExprTok::Div),
        "&" => Some(ConstExprTok::Concat),
        "(" => Some(ConstExprTok::LParen),
        ")" => Some(ConstExprTok::RParen),
        _ => None,
    }
}

/// Tokenizes a multi-atom constant [`ValueClause`] into [`ConstExprTok`] items.
///
/// # Arguments
///
/// * `entry` - Constant [`DataEntry`].
/// * `vc` - Parsed [`ValueClause`].
/// * `const_orig` - Original-case constant name.
/// * `last_data_item` - Preceding data item in the active section.
/// * `stack` - Currently open [`AncestorFrame`] stack.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn tokenize_constant_value_clause(
    entry: &DataEntry,
    vc: &ValueClause,
    const_orig: &str,
    last_data_item: Option<DataItemId>,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) -> Option<Vec<ConstExprTok>> {
    let mut toks = Vec::with_capacity(vc.values.len());
    let mut idx = 0_usize;
    while let Some(vr) = vc.values.get(idx) {
        match &vr.low {
            ValueAtom::Integer(sym) | ValueAtom::Float(sym) => {
                let txt = ctx.interner.resolve_original(*sym).unwrap_or("0");
                toks.push(ConstExprTok::Int(parse_truncated_i128(txt)?));
            }
            ValueAtom::Decimal {
                digits,
                scale,
                sign,
            } => {
                let txt = ctx.interner.resolve_original(*digits).unwrap_or("0");
                let sc = usize::try_from(scale.get().max(0)).unwrap_or(0);
                let int_txt = if sc >= txt.len() {
                    "0"
                } else {
                    txt.get(..txt.len() - sc).unwrap_or("0")
                };
                let mag = parse_truncated_i128(int_txt)?;
                let signed_v = if *sign == coblang_syntax::LiteralSign::Negative {
                    -mag
                } else {
                    mag
                };
                toks.push(ConstExprTok::Int(signed_v));
            }
            ValueAtom::String { bytes, .. } => {
                toks.push(ConstExprTok::Bytes(bytes.clone()));
            }
            ValueAtom::Identifier(sym) => {
                let canon = ctx
                    .interner
                    .resolve_canonical(*sym)
                    .unwrap_or("")
                    .to_owned();
                if let Some(op) = operator_const_expr_tok(&canon) {
                    toks.push(op);
                } else {
                    match canon.as_str() {
                        "NEXT" => {
                            let off = eval_const_next_offset(
                                const_orig,
                                entry.span,
                                last_data_item,
                                out,
                                ctx,
                            )?;
                            toks.push(ConstExprTok::Int(i128::from(off)));
                        }
                        "START" => {
                            let next_vr = vc.values.get(idx + 1)?;
                            let ValueAtom::Identifier(tsym) = next_vr.low else {
                                return None;
                            };
                            idx += 1;
                            let off = eval_const_start_of(const_orig, tsym, entry.span, out, ctx)?;
                            toks.push(ConstExprTok::Int(i128::from(off)));
                        }
                        "LENGTH" => {
                            let next_vr = vc.values.get(idx + 1)?;
                            let ValueAtom::Identifier(tsym) = next_vr.low else {
                                return None;
                            };
                            idx += 1;
                            let len_val = eval_const_length_of(
                                const_orig, tsym, entry.span, stack, out, ctx,
                            )?;
                            toks.push(ConstExprTok::Int(len_val));
                        }
                        _ => match ctx.symtab.resolve_symbol_silent(ctx.scope, *sym, &[]) {
                            Some(ResolvedSymbol::Constant(HirConstValue::Bytes(b))) => {
                                toks.push(ConstExprTok::Bytes(b));
                            }
                            Some(ResolvedSymbol::Constant(HirConstValue::Decimal {
                                text,
                                sign,
                                ..
                            })) => {
                                let txt = ctx.interner.resolve_original(text).unwrap_or("0");
                                let mag = parse_truncated_i128(txt)?;
                                let signed = if sign == HirDecimalSign::Negative {
                                    -mag
                                } else {
                                    mag
                                };
                                toks.push(ConstExprTok::Int(signed));
                            }
                            _ => return None,
                        },
                    }
                }
            }
            ValueAtom::Figurative(_) => return None,
        }
        idx += 1;
    }
    Some(toks)
}

/// Validates and registers a level-`78` or `01 CONSTANT` compile-time constant entry.
///
/// # Arguments
///
/// * `entry` - Constant [`DataEntry`].
/// * `last_data_item` - Preceding data item in the active section (`NEXT` target).
/// * `stack` - Currently open [`AncestorFrame`] stack.
/// * `out` - Partial [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn handle_constant_78(
    entry: &DataEntry,
    last_data_item: Option<DataItemId>,
    stack: &[AncestorFrame],
    out: &SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if entry.level == LevelNumber::Constant78 {
        let default_disp = if ctx.dialect.is_strict_standard_cobol() {
            coblang_diag::FeatureDisposition::Unconformable
        } else {
            coblang_diag::FeatureDisposition::Ok
        };
        let disp = ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::Constant78)
            .copied()
            .unwrap_or(default_disp);
        if matches!(
            disp,
            coblang_diag::FeatureDisposition::Error
                | coblang_diag::FeatureDisposition::Unconformable
        ) {
            let code = if disp == coblang_diag::FeatureDisposition::Unconformable {
                DiagnosticCode::E0009DialectUnconformable
            } else {
                DiagnosticCode::E0007InvalidLayout
            };
            ctx.sink.emit(Diagnostic::error(
                code,
                Some(entry.span),
                String::from("level `78 VALUE` constant is not permitted in active dialect"),
            ));
        }
    }
    if entry.picture.is_some() || entry.occurs.is_some() || entry.redefines.is_some() {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("compile-time constant cannot have `PICTURE`, `OCCURS`, or `REDEFINES`"),
        ));
    }
    let DataEntryName::Named(sym) = entry.name else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("constant entry requires an identifier"),
        ));
        return;
    };
    let const_orig = ctx
        .interner
        .resolve_original(sym)
        .unwrap_or("constant")
        .to_owned();
    let Some(vc) = &entry.value else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            format!("constant item '{const_orig}' requires a VALUE clause"),
        ));
        return;
    };
    let cval = eval_constant_value_clause(entry, vc, &const_orig, last_data_item, stack, out, ctx)
        .unwrap_or_else(|| HirConstValue::Decimal {
            text: ctx.interner.intern("0").unwrap_or(SymbolId::new(0)),
            scale: ScaleFactor::ZERO,
            sign: HirDecimalSign::UnsignedOrEmbedded,
        });
    ctx.symtab.insert_symbol(
        ctx.scope,
        sym,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(cval),
            qualifiers: Vec::new(),
            visibility: entry.flags.global,
        },
    );
}

/// Validates and registers a level-`88` condition-name entry.
///
/// # Arguments
///
/// * `entry` - AST `88` entry.
/// * `parent_cond_item` - Owning conditional variable `(DataItemId, GlobalVisibility)`.
/// * `stack` - Ancestor group stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn handle_condition_88(
    entry: &DataEntry,
    parent_cond_item: Option<(DataItemId, GlobalVisibility)>,
    stack: &[AncestorFrame],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if entry.picture.is_some()
        || entry.usage.is_some()
        || entry.occurs.is_some()
        || entry.redefines.is_some()
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `88` condition-name cannot have `PICTURE`, `USAGE`, `OCCURS`, or `REDEFINES`"),
        ));
    }
    let Some((parent_id, parent_vis, parent_ty)) = parent_cond_item.and_then(|(pid, pvis)| {
        out.items
            .get(pid.as_u32() as usize)
            .map(|it| (pid, pvis, it.ty.clone()))
    }) else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `88` condition-name has no preceding conditional variable"),
        ));
        return;
    };
    let val_role = entry.flags.validation.as_ref().and_then(|v| v.cond88_role);
    let sym = match entry.name {
        DataEntryName::Named(s) => Some(s),
        DataEntryName::Filler if val_role.is_some() => None,
        DataEntryName::Filler => {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry.span),
                String::from("level `88` entry requires a condition-name"),
            ));
            return;
        }
    };
    let Some(vc) = &entry.value else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(entry.span),
            String::from("level `88` condition-name requires a `VALUE` clause"),
        ));
        return;
    };

    let parent_lbl = out
        .items
        .get(parent_id.as_u32() as usize)
        .and_then(|it| it.name)
        .and_then(|s| ctx.interner.resolve_original(s).ok())
        .unwrap_or("item")
        .to_owned();
    let mut ranges = Vec::new();
    for vr in &vc.values {
        check_cond88_atom_domain(&vr.low, &parent_ty, vr.span, ctx);
        if vr.high.is_none() {
            check_cond88_atom_constant_size(&vr.low, &parent_ty, &parent_lbl, entry.span, ctx);
        }
        if let Some(hi) = &vr.high {
            check_cond88_atom_domain(hi, &parent_ty, vr.span, ctx);
            check_range_ordering(&vr.low, hi, vr.span, ctx);
        }
        if let Some(lo_c) =
            crate::m17_charset::atom_to_hir_const_m17(&vr.low, ctx.scope, ctx.symtab, ctx.dialect)
        {
            let hi_c = vr.high.as_ref().and_then(|h| {
                crate::m17_charset::atom_to_hir_const_m17(h, ctx.scope, ctx.symtab, ctx.dialect)
            });
            ranges.push((lo_c, hi_c));
        }
    }

    let false_value = vc.false_value.as_ref().and_then(|fv| {
        crate::m17_charset::atom_to_hir_const_m17(fv, ctx.scope, ctx.symtab, ctx.dialect)
    });
    let idx = out.conditions_88.len();
    let c88_sym = sym.unwrap_or_else(|| {
        ctx.interner
            .intern(&format!("__COBLANG_VAL88_{idx}"))
            .unwrap_or(SymbolId::new(0))
    });
    out.conditions_88.push(HirCondition88 {
        name: c88_sym,
        parent_item: parent_id,
        ranges,
        false_value,
        span: entry.span,
    });
    register_condition_88_entry(
        sym,
        val_role,
        idx,
        (parent_id, parent_vis, entry.span),
        stack,
        out,
        ctx,
    );
}

/// Emits `-Wconstant-expression` warnings when a scalar level-`88` value literal cannot equal `parent_ty`.
///
/// # Arguments
///
/// * `atom` - Level-`88` [`ValueAtom`].
/// * `parent_ty` - Conditional variable [`HirType`].
/// * `parent_lbl` - Conditional variable source name.
/// * `span` - Level-`88` entry span.
/// * `ctx` - Layout context.
pub(super) fn check_cond88_atom_constant_size(
    atom: &ValueAtom,
    parent_ty: &HirType,
    parent_lbl: &str,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match (atom, parent_ty) {
        (
            ValueAtom::Integer(num_sym),
            HirType::ZonedDecimal { digits, scale, .. }
            | HirType::PackedDecimal { digits, scale, .. }
            | HirType::BinaryInt { digits, scale, .. },
        ) => {
            let raw = ctx.interner.resolve_original(*num_sym).unwrap_or("");
            if !raw.starts_with('-') {
                let sig_int = raw.trim_start_matches('+').trim_start_matches('0').len();
                let max_int = usize::from(digits.get())
                    .saturating_sub(usize::try_from(scale.get().max(0)).unwrap_or(0));
                if sig_int > max_int {
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::StrictTyping,
                        Some(span),
                        format!("literal `{raw}` has more digits than `{parent_lbl}`"),
                    ));
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::StrictTyping,
                        Some(span),
                        String::from("expression is always FALSE"),
                    ));
                }
            }
        }
        (
            ValueAtom::Decimal {
                digits: d_sym,
                scale: lit_scale,
                sign,
            },
            HirType::ZonedDecimal { digits, scale, .. }
            | HirType::PackedDecimal { digits, scale, .. }
            | HirType::BinaryInt { digits, scale, .. },
        ) => {
            if *sign != coblang_syntax::LiteralSign::Negative {
                let d_txt = ctx.interner.resolve_original(*d_sym).unwrap_or("");
                let ls = usize::try_from(lit_scale.get().max(0)).unwrap_or(0);
                let int_len = d_txt.len().saturating_sub(ls);
                let sig_int = d_txt
                    .get(..int_len)
                    .unwrap_or("")
                    .trim_start_matches('0')
                    .len();
                let max_int = usize::from(digits.get())
                    .saturating_sub(usize::try_from(scale.get().max(0)).unwrap_or(0));
                if sig_int > max_int {
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::StrictTyping,
                        Some(span),
                        format!("literal has more digits than `{parent_lbl}`"),
                    ));
                    ctx.sink.emit(Diagnostic::warning(
                        DiagnosticCode::W0006GeneralWarning,
                        WarningGroup::StrictTyping,
                        Some(span),
                        String::from("expression is always FALSE"),
                    ));
                }
            }
        }
        (
            ValueAtom::String { bytes, .. },
            HirType::Alphanumeric { byte_len, .. } | HirType::Alphabetic { byte_len, .. },
        ) => {
            let max_len = *byte_len as usize;
            if bytes.len() > max_len
                && bytes
                    .get(max_len..)
                    .is_some_and(|tail| tail.iter().any(|&b| b != b' '))
            {
                let lit_preview = String::from_utf8_lossy(bytes);
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::StrictTyping,
                    Some(span),
                    format!("literal `{lit_preview}` is longer than `{parent_lbl}`"),
                ));
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::StrictTyping,
                    Some(span),
                    String::from("expression is always FALSE"),
                ));
            }
        }
        _ => {}
    }
}

/// Records optional `VALIDATE` `88` role metadata and inserts a named level-`88` symbol into `ctx.symtab`.
///
/// # Arguments
///
/// * `sym` - Optional condition-88 identifier (`None` for unnamed `88 VALID`/`INVALID` entries).
/// * `val_role` - Optional `VALIDATE` `88` role (`Valid` vs `Invalid`).
/// * `idx` - Index in `out.conditions_88`.
/// * `parent` - Owning conditional variable `(DataItemId, GlobalVisibility, SourceSpan)`.
/// * `stack` - Ancestor group stack.
/// * `out` - Output [`SolvedDataLayout`].
/// * `ctx` - Layout context.
pub(super) fn register_condition_88_entry(
    sym: Option<SymbolId>,
    val_role: Option<coblang_syntax::ast::Validate88Role>,
    idx: usize,
    parent: (DataItemId, GlobalVisibility, SourceSpan),
    stack: &[AncestorFrame],
    out: &mut SolvedDataLayout,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (parent_id, parent_vis, cond_span) = parent;
    match val_role {
        Some(coblang_syntax::ast::Validate88Role::Valid) => {
            out.validation_rules
                .entry(parent_id)
                .or_default()
                .valid_88_indices
                .push(idx);
        }
        Some(coblang_syntax::ast::Validate88Role::Invalid) => {
            out.validation_rules
                .entry(parent_id)
                .or_default()
                .invalid_88_indices
                .push(idx);
        }
        None => {}
    }

    let Some(sym) = sym else {
        return;
    };
    let mut quals = build_qualifiers(stack, ctx.file_qual);
    if let Some(p_name) = out
        .items
        .get(parent_id.as_u32() as usize)
        .and_then(|it| it.name)
        && quals.first() != Some(&p_name)
    {
        quals.insert(0, p_name);
    }
    let dup_88 = out
        .conditions_88
        .get(..idx)
        .into_iter()
        .flatten()
        .any(|c| c.parent_item == parent_id && c.name == sym)
        || quals.contains(&sym);
    if dup_88 {
        let lbl = ctx.interner.resolve_original(sym).unwrap_or("condition");
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0003Redefinition,
            WarningGroup::Redefinition,
            Some(cond_span),
            format!("redefinition of `{lbl}`"),
        ));
    }
    ctx.symtab.insert_symbol(
        ctx.scope,
        sym,
        SymbolCandidate {
            target: ResolvedSymbol::Condition88(idx),
            qualifiers: quals,
            visibility: parent_vis,
        },
    );
}

/// Validates a non-`88` `VALUE` clause against item residency, `REDEFINES`, `ODO`, `OCCURS`, and `HirType`.
///
/// # Arguments
///
/// * `entry_and_vc` - `(entry, vc)` pair.
/// * `ty_and_dims` - `(ty, dims)` pair.
/// * `scope_flags` - Structural group/`REDEFINES`/`ODO` nesting flags.
/// * `ctx` - Layout context.
pub(super) fn validate_value_clause(
    entry_and_vc: (&DataEntry, &ValueClause),
    ty_and_dims: (&HirType, &[HirOccursDim]),
    scope_flags: ValueClauseScope,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    let (entry, vc) = entry_and_vc;
    let (ty, dims) = ty_and_dims;
    if matches!(ctx.section, HirStorageSection::FileSection(_))
        && matches!(ctx.dialect.base_dialect, Dialect::Cobol85)
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(vc.span),
            String::from("`VALUE` clause is not permitted in `FILE SECTION` in COBOL-85"),
        ));
    }
    if matches!(scope_flags.redefines, RedefinesNesting::UnderRedefines)
        && !(matches!(entry.name, DataEntryName::Filler)
            && ctx.dialect.base_dialect == Dialect::Cobol2023)
        && ctx.dialect.base_dialect != Dialect::MicroFocus
        && ctx
            .dialect
            .feature_rules
            .get(&coblang_diag::FeatureRuleKey::RedefinesWithValue)
            != Some(&coblang_diag::FeatureDisposition::Ok)
    {
        if matches!(
            ctx.dialect.base_dialect,
            Dialect::Cobol85 | Dialect::Cobol2002 | Dialect::Cobol2014
        ) && ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Strict
        {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(vc.span),
                String::from("`VALUE` clause is not permitted on or under a `REDEFINES` item"),
            ));
        } else {
            ctx.sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(vc.span),
                String::from("initial `VALUE` clause ignored for `REDEFINES` item"),
            ));
        }
    }
    if matches!(scope_flags.odo, OdoNesting::UnderOdo)
        && matches!(
            ctx.dialect.base_dialect,
            Dialect::Cobol85 | Dialect::Cobol2014
        )
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(vc.span),
            String::from("`VALUE` clause is not permitted with `OCCURS DEPENDING ON`"),
        ));
    }

    validate_value_arity_against_dims(entry, vc, dims, scope_flags.kind, ctx);

    match scope_flags.kind {
        EntryKind::Group => {
            for vr in &vc.values {
                if matches!(
                    vr.low,
                    ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_)
                ) {
                    emit_value_type_warning_or_error(
                        vr.span,
                        String::from("alphanumeric value is expected for group item"),
                        ctx,
                    );
                }
            }
        }
        EntryKind::Elementary => {
            for vr in &vc.values {
                if vr.high.is_some() {
                    ctx.sink.emit(Diagnostic::error(
                        DiagnosticCode::E0008TypeMismatch,
                        Some(vr.span),
                        String::from(
                            "`VALUE ... THRU` range is only valid on level `88` condition-names",
                        ),
                    ));
                }
                check_atom_domain(&vr.low, ty, vr.span, ctx);
            }
        }
    }
}

/// Validates `VALUE` / `VALUES ARE` element counts against `OCCURS` table dimensions.
///
/// # Arguments
///
/// * `entry` - Owning AST [`DataEntry`].
/// * `vc` - Parsed [`ValueClause`].
/// * `dims` - Effective [`HirOccursDim`] slice.
/// * `entry_kind` - Whether `entry` is a group or elementary item.
/// * `ctx` - Layout context.
pub(super) fn validate_value_arity_against_dims(
    entry: &DataEntry,
    vc: &ValueClause,
    dims: &[HirOccursDim],
    entry_kind: EntryKind,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if dims.is_empty() {
        if vc.values.len() > 1 {
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(vc.span),
                String::from("unexpected `VALUES ARE` multiple values for non-table item"),
            ));
        } else if entry.clause_counts.value_form
            == coblang_syntax::ast::ValueKeywordForm::PluralValues
        {
            if ctx.dialect.explicit_relax_syntax
                == coblang_diag::ExplicitSyntaxRelaxation::ExplicitlyRelaxed
            {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Obsolete,
                    Some(vc.span),
                    String::from("unexpected `VALUES ARE` on non-table item"),
                ));
            } else if ctx.dialect.base_dialect != Dialect::Default {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(vc.span),
                    String::from("unexpected `VALUES ARE` on non-table item"),
                ));
            }
        }
    } else if matches!(entry_kind, EntryKind::Elementary) {
        let max_elems = dims.iter().fold(1_u64, |acc, d| {
            acc.saturating_mul(u64::from(if d.max == u32::MAX { 1 } else { d.max.max(1) }))
        });
        if vc.values.len() as u64 > max_elems {
            let entry_start = SourceSpan::new(
                entry.span.file_id,
                entry.span.start,
                coblang_common::ByteLength::new(1),
                entry.span.expansion_id,
            );
            ctx.sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(entry_start),
                format!(
                    "elements in `VALUE` clause ({}) exceed max table occurrences ({max_elems})",
                    vc.values.len()
                ),
            ));
        }
    }
}

/// Emits a `WarningGroup::Truncate` warning when `relaxed_syntax == Relaxed` and an error under `Strict`.
///
/// # Arguments
///
/// * `span` - Value span.
/// * `message` - Diagnostic message.
/// * `ctx` - Layout context.
pub(super) fn emit_value_type_warning_or_error(
    span: SourceSpan,
    message: String,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed {
        ctx.sink.emit(Diagnostic::warning(
            DiagnosticCode::W0004Truncate,
            WarningGroup::Obsolete,
            Some(span),
            message,
        ));
    } else {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            message,
        ));
    }
}

/// Checks compatibility of a level-`88` condition-name `ValueAtom` with `ty` (allowing signed/out-of-range
/// numeric literals that are diagnosed via `-Wconstant-expression` rather than unsigned `VALUE` errors).
///
/// # Arguments
///
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Parent [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
pub(super) fn check_cond88_atom_domain(
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if matches!(atom, ValueAtom::Integer(_) | ValueAtom::Decimal { .. })
        && matches!(
            ty.category(),
            DataCategory::Numeric | DataCategory::NumericEdited
        )
    {
        return;
    }
    check_atom_domain(atom, ty, span, ctx);
}

/// Checks compatibility of a `ValueAtom` with `ty` (numeric vs string, sign, precision, length).
///
/// # Arguments
///
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Target [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
pub(super) fn check_atom_domain(
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    if let ValueAtom::Identifier(sym) = atom
        && crate::m17_charset::atom_to_hir_const_m17(atom, ctx.scope, ctx.symtab, ctx.dialect)
            .is_none()
    {
        let lbl = ctx.interner.resolve_original(*sym).unwrap_or("<ident>");
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0003Syntax,
            Some(span),
            format!("syntax error, unexpected Identifier `{lbl}`"),
        ));
        return;
    }
    let cat = if matches!(
        ty,
        HirType::ZonedDecimal {
            blank_zero: BlankZeroSpec::BlankWhenZero,
            ..
        }
    ) {
        DataCategory::NumericEdited
    } else {
        ty.category()
    };
    match cat {
        DataCategory::Numeric => check_numeric_atom_domain(atom, ty, span, ctx),
        DataCategory::Alphabetic
        | DataCategory::Alphanumeric
        | DataCategory::AlphanumericEdited => check_alpha_atom_domain(cat, atom, ty, span, ctx),
        DataCategory::National => check_national_atom_domain(atom, ty, span, ctx),
        DataCategory::NumericEdited => check_numeric_edited_atom_domain(atom, ty, span, ctx),
        _ => {}
    }
}

/// Validates a `VALUE` atom assigned to a [`DataCategory::Numeric`] item.
///
/// # Arguments
///
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Target numeric [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
pub(super) fn check_numeric_atom_domain(
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match atom {
        ValueAtom::String { prefix, .. } => {
            if *prefix == coblang_syntax::StringPrefix::HpOctal {
                return;
            }
            if ctx.dialect.relaxed_syntax == RelaxedSyntaxMode::Relaxed
                && matches!(ctx.dialect.base_dialect, Dialect::Gnu | Dialect::Default)
            {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0006GeneralWarning,
                    WarningGroup::Others,
                    Some(span),
                    String::from("numeric value is expected"),
                ));
            } else {
                emit_value_type_warning_or_error(
                    span,
                    String::from("non-numeric literal in `VALUE` clause of numeric data item"),
                    ctx,
                );
            }
        }
        ValueAtom::Figurative(fig) => {
            if !matches!(fig, FigurativeValue::Zero) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from(
                        "invalid figurative constant for numeric data item (only `ZERO` allowed)",
                    ),
                ));
            }
        }
        ValueAtom::Integer(sym) => {
            let text = ctx
                .interner
                .resolve_original(*sym)
                .unwrap_or("0")
                .to_owned();
            if text.starts_with(['+', '-']) && is_unsigned_numeric(ty) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("signed `VALUE` literal on unsigned numeric data item"),
                ));
            }
            check_numeric_value_fit(text.trim_start_matches(['+', '-']), 0, ty, span, ctx);
        }
        ValueAtom::Decimal {
            digits,
            scale,
            sign,
        } => {
            if *sign != coblang_syntax::LiteralSign::Unsigned && is_unsigned_numeric(ty) {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("signed `VALUE` literal on unsigned numeric data item"),
                ));
            }
            let d_str = ctx
                .interner
                .resolve_original(*digits)
                .unwrap_or("0")
                .to_owned();
            check_numeric_value_fit(&d_str, scale.get(), ty, span, ctx);
        }
        _ => {}
    }
}

/// Validates a `VALUE` atom assigned to an alphabetic or alphanumeric item.
///
/// # Arguments
///
/// * `cat` - Target [`DataCategory`].
/// * `atom` - Literal/figurative value atom.
/// * `ty` - Target [`HirType`].
/// * `span` - Value span.
/// * `ctx` - Layout context.
pub(super) fn check_alpha_atom_domain(
    cat: DataCategory,
    atom: &ValueAtom,
    ty: &HirType,
    span: SourceSpan,
    ctx: &mut SectionLayoutCtx<'_>,
) {
    match atom {
        ValueAtom::Integer(_) | ValueAtom::Decimal { .. } | ValueAtom::Float(_) => {
            emit_value_type_warning_or_error(
                span,
                String::from(
                    "numeric literal is not permitted in `VALUE` of alphanumeric/alphabetic item",
                ),
                ctx,
            );
        }
        ValueAtom::Figurative(fig) => {
            if cat == DataCategory::Alphabetic
                && !matches!(fig, FigurativeValue::Space | FigurativeValue::All(_))
            {
                ctx.sink.emit(Diagnostic::error(
                    DiagnosticCode::E0008TypeMismatch,
                    Some(span),
                    String::from("invalid figurative constant in `VALUE` of alphabetic item"),
                ));
            }
        }
        ValueAtom::String { bytes, .. } => {
            if cat == DataCategory::Alphabetic
                && !bytes.iter().all(|b| b.is_ascii_alphabetic() || *b == b' ')
            {
                emit_value_type_warning_or_error(
                    span,
                    String::from("`PIC A` alphabetic `VALUE` may only contain letters and spaces"),
                    ctx,
                );
            }
            let cap = ty.static_byte_size() as usize;
            if bytes.len() > cap {
                ctx.sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0004Truncate,
                    WarningGroup::Obsolete,
                    Some(span),
                    format!(
                        "`VALUE` literal length ({}) exceeds item size ({cap})",
                        bytes.len()
                    ),
                ));
            }
        }
        ValueAtom::Identifier(_) => {}
    }
}
