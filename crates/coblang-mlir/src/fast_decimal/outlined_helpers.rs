//! Cohesive `outlined_helpers` submodule for `fast_decimal`.

use super::bcd_comp3::{
    emit_extract_decimal_digits_i8, emit_pack_nibbles_to_comp3,
    emit_pack_nibbles_to_unsigned_zoned_ascii, emit_udiv_rem_u128_by_pow10,
    emit_unpack_zoned_display_inline,
};
use super::binary_and_rescale::{
    check_and_wrap_store_value, emit_resolve_store_pack_neg, emit_store_fast_decimal_value,
    emit_store_or_hoist_fast_decimal_value, eval_and_round_plan_rhs,
};
use super::policy_and_plan::emit_pow10_const;
use super::pow10_math::{emit_unpack_comp3_to_int_inline, emit_unpack_unsigned_zoned_ascii_inline};
use super::zoned_overpunch::{
    emit_apply_iso_rounding, emit_pack_nibbles_to_zoned_display, emit_unsigned_div_rem_inline,
};
use super::{
    CachedFastDecimal, Comp3PackSpec, EvaluatedPlanRhs, FastDecimalArithEmitSpec,
    FastDecimalArithPlan, FastDecimalBlockCache, FastDecimalCmpPlan, FastDecimalExpr,
    FastDecimalLoadKind, FastDecimalRhs, FastDecimalStoreKind, FastDecimalStoreReq,
    FastNumericWidth, GuardedDecimalStoreCtx, IsoRoundingSpec, OutlinedDecimalHelperKey,
    PackedBcdUnpackSpec, PackedSignRule, PreWrapRoundedVal, StorePackNegReq, ZonedDisplayPackSpec,
    ZonedDisplayUnpackSpec, emit_uint256_const, eval_fast_decimal_expr_ok,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, finish_ok, keep_ok, keep_unit,
    lower_place_view_ok, lower_stmt_slice_ok,
};
use coblang_common::{DataItemId, DigitCount, PackedByteLen, Result};
use coblang_decimal::{OverpunchDialect, Uint256};
use coblang_hir::{BlankZeroSpec, HirPlace, HirRelOp, HirRounding, NumericSignSpec};
use coblang_pic::{FastEditSlotOp, FastFloatSymbol, FastNumericEditTemplate, HardDigitPresence};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, func, scf};
use melior::ir::attribute::{IntegerAttribute, StringAttribute, TypeAttribute};
use melior::ir::block::BlockLike;
use melior::ir::operation::OperationBuilder;
use melior::ir::r#type::{FunctionType, IntegerType};
use melior::ir::{
    Attribute, Block, Identifier, Location, Region, RegionLike, Type, Value, ValueLike,
};
use std::collections::{BTreeMap, BTreeSet};

/// Packs `(signed_val, pack_neg)` (`Bits64` or `Bits128`) back into `dst_ptr` on loop exit.
///
/// # Arguments
///
/// * `hoisted_vals` - `(signed_val, pack_neg)` loaded from hoisted loop `alloca`s.
/// * `dst_kind` - Destination [`FastDecimalStoreKind`].
/// * `dst_ptr` - Destination byte pointer (`!llvm.ptr`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(crate) fn emit_pack_signed_fast_decimal_value<'ctx, 'b, 'e: 'b>(
    hoisted_vals: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    dst_kind: FastDecimalStoreKind,
    dst_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let (signed_val, pack_neg) = hoisted_vals;
    let raw = state.ctx.raw();
    let store_w = dst_kind.stored_width();
    let zero = emit_uint256_const(Uint256::ZERO, store_w, block, prog_ctx, state, loc);
    let alg_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, signed_val, zero, loc),
        prog_ctx.fallback_val,
    );
    let neg_mag = append_val(
        block,
        arith::subi(zero, signed_val, loc),
        prog_ctx.fallback_val,
    );
    let mag_store = append_val(
        block,
        arith::select(alg_neg, neg_mag, signed_val, loc),
        prog_ctx.fallback_val,
    );
    emit_store_fast_decimal_value(
        (mag_store, pack_neg, signed_val),
        dst_kind,
        dst_ptr,
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Recursively collects non-aliased scalar `PackedBcd`, `UnsignedAsciiZoned`, and `ZonedDisplay` loads inside `expr`.
///
/// # Arguments
///
/// * `expr` - Verified [`FastDecimalExpr`] tree.
/// * `non_aliased` - Eligible standalone scalar [`DataItemId`] set.
/// * `loads` - Map populated with `(DataItemId -> (HirPlace, FastDecimalLoadKind, scale, max_digits))`.
pub(crate) fn collect_fast_decimal_expr_loads<'a>(
    expr: &FastDecimalExpr<'a>,
    non_aliased: &BTreeSet<DataItemId>,
    loads: &mut BTreeMap<DataItemId, (&'a HirPlace, FastDecimalLoadKind, i16, u8)>,
) {
    match expr {
        FastDecimalExpr::Const { .. } => {}
        FastDecimalExpr::Load {
            place,
            kind,
            scale,
            max_digits,
        } => {
            if place.subscripts.is_empty()
                && non_aliased.contains(&place.item)
                && matches!(
                    kind,
                    FastDecimalLoadKind::PackedBcd { .. }
                        | FastDecimalLoadKind::UnsignedAsciiZoned { .. }
                        | FastDecimalLoadKind::ZonedDisplay { .. }
                )
            {
                let _ignored =
                    loads
                        .entry(place.item)
                        .or_insert((*place, *kind, *scale, *max_digits));
            }
        }
        FastDecimalExpr::Neg { inner, .. } => {
            collect_fast_decimal_expr_loads(inner, non_aliased, loads);
        }
        FastDecimalExpr::AddSub { lhs, rhs, .. } | FastDecimalExpr::Mul { lhs, rhs, .. } => {
            collect_fast_decimal_expr_loads(lhs, non_aliased, loads);
            collect_fast_decimal_expr_loads(rhs, non_aliased, loads);
        }
        FastDecimalExpr::IntModRem {
            dividend, divisor, ..
        } => {
            collect_fast_decimal_expr_loads(dividend, non_aliased, loads);
            collect_fast_decimal_expr_loads(divisor, non_aliased, loads);
        }
    }
}

/// Collects non-aliased scalar `PackedBcd`, `UnsignedAsciiZoned`, and `ZonedDisplay` loads and stores in `plan`.
///
/// # Arguments
///
/// * `plan` - Verified [`FastDecimalArithPlan`].
/// * `non_aliased` - Eligible standalone scalar [`DataItemId`] set.
/// * `loads` - Map populated with scalar decimal loads.
/// * `stores` - Map populated with `(DataItemId -> (HirPlace, FastDecimalStoreKind, scale))`.
pub(crate) fn collect_fast_decimal_plan_accesses<'a>(
    plan: &FastDecimalArithPlan<'a>,
    non_aliased: &BTreeSet<DataItemId>,
    loads: &mut BTreeMap<DataItemId, (&'a HirPlace, FastDecimalLoadKind, i16, u8)>,
    stores: &mut BTreeMap<DataItemId, (&'a HirPlace, FastDecimalStoreKind, i16)>,
) {
    match &plan.rhs {
        FastDecimalRhs::Expr { expr: e, .. } => {
            collect_fast_decimal_expr_loads(e, non_aliased, loads);
        }
        FastDecimalRhs::TopDiv {
            dividend, divisor, ..
        } => {
            collect_fast_decimal_expr_loads(dividend, non_aliased, loads);
            collect_fast_decimal_expr_loads(divisor, non_aliased, loads);
        }
    }
    if plan.dst_place.subscripts.is_empty()
        && non_aliased.contains(&plan.dst_place.item)
        && matches!(
            plan.dst_kind,
            FastDecimalStoreKind::PackedBcd { .. }
                | FastDecimalStoreKind::UnsignedAsciiZoned { .. }
                | FastDecimalStoreKind::ZonedDisplay { .. }
        )
    {
        let _ignored = stores.entry(plan.dst_place.item).or_insert((
            plan.dst_place,
            plan.dst_kind,
            plan.dst_scale,
        ));
    }
}

/// Emits a guarded `scf.if` diamond yielding the live signed SSA value into `bb_cache` for a cacheable scalar destination.
///
/// # Arguments
///
/// * `gctx` - Pre-evaluated store payload and exception predicates.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_cached_guarded_decimal_arith<'ctx, 'b, 'e: 'b>(
    gctx: &GuardedDecimalStoreCtx<'_, '_, '_, 'ctx, 'b>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let plan = gctx.spec.plan;
    let store_w = plan.dst_kind.stored_width();
    let store_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), store_w.bit_width()).into();
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    if gctx.has_se {
        keep_unit(
            crate::lower_m13::emit_note_ec_size_error(
                (gctx.div_zero, gctx.proh_err),
                gctx.spec.span,
                &then_blk,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
    }
    lower_stmt_slice_ok(gctx.spec.se_handlers.0, &then_blk, prog_ctx, state);
    let (lk, md) = plan.dst_kind.to_load_kind_and_digits();
    let load_e = FastDecimalExpr::Load {
        place: plan.dst_place,
        kind: lk,
        scale: plan.dst_scale,
        max_digits: md,
    };
    let untouched_v = eval_fast_decimal_expr_ok(
        &load_e,
        store_w,
        &FastDecimalBlockCache::new(),
        &then_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[untouched_v], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    emit_store_or_hoist_fast_decimal_value(&gctx.store_req, &else_blk, prog_ctx, state, loc);
    let _ignored = else_blk.append_operation(scf::r#yield(&[gctx.store_req.signed_store], loc));
    let live_val = append_val(
        block,
        scf::r#if(gctx.guard_cond, &[store_ty], then_reg, else_reg, loc),
        prog_ctx.fallback_val,
    );
    bb_cache.insert(
        plan.dst_place.item,
        CachedFastDecimal {
            signed_val: live_val,
            width: store_w,
            scale: plan.dst_scale,
        },
    );
}

/// Emits a void guarded `scf.if` diamond for an aliased, subscripted, or `NOT ON SIZE ERROR` destination.
///
/// # Arguments
///
/// * `gctx` - Pre-evaluated store payload and exception predicates.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_uncached_guarded_decimal_arith<'ctx, 'b, 'e: 'b>(
    gctx: &GuardedDecimalStoreCtx<'_, '_, '_, 'ctx, 'b>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    if gctx.has_se {
        keep_unit(
            crate::lower_m13::emit_note_ec_size_error(
                (gctx.div_zero, gctx.proh_err),
                gctx.spec.span,
                &then_blk,
                prog_ctx,
                state,
                loc,
            ),
            state,
        );
    }
    lower_stmt_slice_ok(gctx.spec.se_handlers.0, &then_blk, prog_ctx, state);
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));

    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    emit_store_or_hoist_fast_decimal_value(&gctx.store_req, &else_blk, prog_ctx, state, loc);
    lower_stmt_slice_ok(gctx.spec.se_handlers.1, &else_blk, prog_ctx, state);
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(gctx.guard_cond, &[], then_reg, else_reg, loc));
    bb_cache.remove(gctx.spec.plan.dst_place.item);
}

/// Dispatches guarded (`SIZE ERROR` or `TopDiv`) decimal emission via cached or uncached `scf.if`.
///
/// # Arguments
///
/// * `gctx` - Pre-evaluated store payload and exception predicates.
/// * `can_cache_dst` - Whether the destination scalar is eligible for `bb_cache` insertion.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn dispatch_guarded_decimal_arith<'ctx, 'b, 'e: 'b>(
    gctx: &GuardedDecimalStoreCtx<'_, '_, '_, 'ctx, 'b>,
    can_cache_dst: bool,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    if gctx.has_se {
        bb_cache.clear();
    }
    if can_cache_dst {
        emit_cached_guarded_decimal_arith(gctx, bb_cache, block, prog_ctx, state, loc);
    } else {
        emit_uncached_guarded_decimal_arith(gctx, bb_cache, block, prog_ctx, state, loc);
    }
}

/// Updates `bb_cache` for `plan.dst_place.item` after an unguarded decimal store.
///
/// # Arguments
///
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `plan` - Active `FastDecimalArithPlan`.
/// * `signed_store` - Stored signed SSA value.
/// * `can_cache_dst` - Whether `plan.dst_place` is eligible for caching.
pub(super) fn update_bb_cache_after_unguarded_store<'ctx, 'b>(
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    plan: &FastDecimalArithPlan<'_>,
    signed_store: Value<'ctx, 'b>,
    can_cache_dst: bool,
) {
    if can_cache_dst {
        bb_cache.insert(
            plan.dst_place.item,
            CachedFastDecimal {
                signed_val: signed_store,
                width: plan.dst_kind.stored_width(),
                scale: plan.dst_scale,
            },
        );
    } else {
        bb_cache.remove(plan.dst_place.item);
    }
}

/// Emits inline MLIR for a `FastDecimalArithPlan` (including `ROUNDED`, `ON SIZE ERROR`, and basic-block SSA register caching).
///
/// # Arguments
///
/// * `spec` - Arithmetic plan, `SIZE ERROR` handler slices, source span, and non-aliased set.
/// * `bb_cache` - Mutable basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates `CoblangError` if operand, destination, or `SIZE ERROR` handler lowering fails.
pub(crate) fn emit_fast_decimal_arith<'ctx, 'b, 'e: 'b>(
    spec: &FastDecimalArithEmitSpec<'_, '_>,
    bb_cache: &mut FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let plan = spec.plan;
    let (on_se, not_se) = spec.se_handlers;
    let has_se = !on_se.is_empty() || !not_se.is_empty();
    let is_top_div = matches!(plan.rhs, FastDecimalRhs::TopDiv { .. });
    let loc = state.loc_or_unknown(spec.span);

    let fb = prog_ctx.fallback_val;
    let fallback_rhs = EvaluatedPlanRhs {
        rounded_mag: fb,
        true_neg: fb,
        div_zero: fb,
        proh_err: fb,
        eval_w: FastNumericWidth::Bits64,
    };
    let rhs_out = keep_ok(
        eval_and_round_plan_rhs(plan, bb_cache, block, prog_ctx, state, loc),
        fallback_rhs,
        state,
    );
    let pre_wrap = PreWrapRoundedVal {
        rounded_mag: rhs_out.rounded_mag,
        true_neg: rhs_out.true_neg,
        eval_w: rhs_out.eval_w,
    };
    let (mag_store, alg_neg, cap_ov, signed_store) =
        check_and_wrap_store_value(&pre_wrap, plan.dst_kind, block, prog_ctx, state, loc);
    let dst_view = lower_place_view_ok(plan.dst_place, block, prog_ctx, state);
    let pack_req = StorePackNegReq {
        plan,
        pre_wrap,
        alg_neg,
        dst_ptr: dst_view.ptr,
    };
    let final_neg = emit_resolve_store_pack_neg(&pack_req, block, prog_ctx, state, loc);
    let can_cache_dst = plan.dst_place.subscripts.is_empty()
        && spec.non_aliased.contains(&plan.dst_place.item)
        && not_se.is_empty();
    let store_req = FastDecimalStoreReq {
        mag_store,
        pack_neg: final_neg,
        signed_store,
        dst_place: plan.dst_place,
        dst_kind: plan.dst_kind,
        dst_ptr: dst_view.ptr,
    };

    if has_se || is_top_div {
        let guard_cond = if has_se {
            let err1 = append_val(
                block,
                arith::ori(rhs_out.div_zero, rhs_out.proh_err, loc),
                fb,
            );
            append_val(block, arith::ori(err1, cap_ov, loc), fb)
        } else {
            rhs_out.div_zero
        };
        let gctx = GuardedDecimalStoreCtx {
            spec,
            store_req,
            guard_cond,
            div_zero: rhs_out.div_zero,
            proh_err: rhs_out.proh_err,
            has_se,
        };
        dispatch_guarded_decimal_arith(&gctx, can_cache_dst, bb_cache, block, prog_ctx, state, loc);
        return Ok(());
    }

    emit_store_or_hoist_fast_decimal_value(&store_req, block, prog_ctx, state, loc);
    update_bb_cache_after_unguarded_store(bb_cache, plan, signed_store, can_cache_dst);
    finish_ok((), state)
}

/// Emits an inline `i1` relational comparison for [`FastDecimalCmpPlan`].
///
/// # Arguments
///
/// * `op` - Relational operator (`Eq`, `Ne`, `Lt`, `Le`, `Gt`, `Ge`).
/// * `plan` - Classified [`FastDecimalCmpPlan`].
/// * `bb_cache` - Active basic-block SSA register cache.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if operand evaluation fails.
pub(crate) fn emit_fast_decimal_cmp<'ctx, 'b, 'e: 'b>(
    op: HirRelOp,
    plan: &FastDecimalCmpPlan<'_>,
    bb_cache: &FastDecimalBlockCache<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let w = plan.eval_width;
    let mut lv = eval_fast_decimal_expr_ok(&plan.lhs, w, bb_cache, block, prog_ctx, state, loc);
    let mut rv = eval_fast_decimal_expr_ok(&plan.rhs, w, bb_cache, block, prog_ctx, state, loc);
    if plan.align.lhs_scale_up > 0 {
        let f = emit_pow10_const(plan.align.lhs_scale_up, w, block, prog_ctx, state, loc);
        lv = append_val(block, arith::muli(lv, f, loc), prog_ctx.fallback_val);
    }
    if plan.align.rhs_scale_up > 0 {
        let f = emit_pow10_const(plan.align.rhs_scale_up, w, block, prog_ctx, state, loc);
        rv = append_val(block, arith::muli(rv, f, loc), prog_ctx.fallback_val);
    }
    let pred = match op {
        HirRelOp::Eq => CmpiPredicate::Eq,
        HirRelOp::Ne => CmpiPredicate::Ne,
        HirRelOp::Lt => CmpiPredicate::Slt,
        HirRelOp::Le => CmpiPredicate::Sle,
        HirRelOp::Gt => CmpiPredicate::Sgt,
        HirRelOp::Ge => CmpiPredicate::Sge,
    };
    finish_ok(
        append_val(
            block,
            arith::cmpi(state.ctx.raw(), pred, lv, rv, loc),
            prog_ctx.fallback_val,
        ),
        state,
    )
}

impl OutlinedDecimalHelperKey {
    /// Returns a deterministic, collision-free private symbol name for `self`.
    #[must_use]
    pub(super) fn symbol_name(self) -> String {
        match self {
            Self::UnpackPackedBcd {
                byte_len,
                digits,
                sign_rule,
            } => format!(
                "__cobol_dec_unpack_bcd_{}b_{}d_{}",
                byte_len.get(),
                digits.get(),
                packed_sign_tag(sign_rule),
            ),
            Self::PackPackedBcd { digits, sign_rule } => format!(
                "__cobol_dec_pack_bcd_{}d_{}",
                digits.get(),
                packed_sign_tag(sign_rule),
            ),
            Self::UnpackUnsignedAsciiZoned { byte_len } => {
                format!("__cobol_dec_unpack_uzoned_{byte_len}d")
            }
            Self::PackUnsignedAsciiZoned { digits } => {
                format!("__cobol_dec_pack_uzoned_{}d", digits.get())
            }
            Self::UnpackZonedDisplay {
                digits,
                sign,
                dialect,
            } => format!(
                "__cobol_dec_unpack_zoned_{}d_{}_{}",
                digits.get(),
                numeric_sign_tag(sign),
                overpunch_dialect_tag(dialect),
            ),
            Self::PackZonedDisplay {
                digits,
                sign,
                dialect,
            } => format!(
                "__cobol_dec_pack_zoned_{}d_{}_{}",
                digits.get(),
                numeric_sign_tag(sign),
                overpunch_dialect_tag(dialect),
            ),
            Self::UdivRemPow10Rounded {
                width,
                exp,
                rounding,
            } => format!(
                "__cobol_dec_udiv_pow10_i{}_e{exp}_{}",
                width.bit_width(),
                rounding_tag(rounding),
            ),
            Self::UremPow10U128 { exp } => format!("__cobol_dec_urem_pow10_i128_e{exp}"),
            Self::TopDivRemRounded { width, rounding } => format!(
                "__cobol_dec_topdiv_i{}_{}",
                width.bit_width(),
                rounding_tag(rounding),
            ),
        }
    }
}

/// Returns a short symbol suffix for [`PackedSignRule`].
///
/// # Arguments
///
/// * `rule` - BCD sign nibble convention.
pub(super) const fn packed_sign_tag(rule: PackedSignRule) -> &'static str {
    match rule {
        PackedSignRule::SignedStandard => "s",
        PackedSignRule::UnsignedStandardF => "uf",
        PackedSignRule::UnsignedComp6NoSignNibble => "c6",
    }
}

/// Returns a short symbol suffix for [`NumericSignSpec`].
///
/// # Arguments
///
/// * `sign` - Zoned sign placement and mode.
pub(super) const fn numeric_sign_tag(sign: NumericSignSpec) -> &'static str {
    match sign {
        NumericSignSpec::Unsigned => "u",
        NumericSignSpec::EmbeddedLeading => "el",
        NumericSignSpec::EmbeddedTrailing => "et",
        NumericSignSpec::SeparateLeading => "sl",
        NumericSignSpec::SeparateTrailing => "st",
    }
}

/// Returns a short symbol suffix for [`OverpunchDialect`].
///
/// # Arguments
///
/// * `dialect` - Overpunch byte dialect.
pub(super) const fn overpunch_dialect_tag(dialect: OverpunchDialect) -> &'static str {
    match dialect {
        OverpunchDialect::AsciiGnu => "gnu",
        OverpunchDialect::Cobol85Standard => "c85",
        OverpunchDialect::MicroFocus => "mf",
        OverpunchDialect::EbcdicIbm => "ebc",
    }
}

/// Returns a short symbol suffix for [`HirRounding`].
///
/// # Arguments
///
/// * `rounding` - ISO rounding mode.
pub(super) const fn rounding_tag(rounding: HirRounding) -> &'static str {
    match rounding {
        HirRounding::Truncate => "trunc",
        HirRounding::NearestAwayFromZero => "nafz",
        HirRounding::NearestEven => "neven",
        HirRounding::NearestTowardZero => "ntz",
        HirRounding::AwayFromZero => "afz",
        HirRounding::TowardGreater => "tgr",
        HirRounding::TowardLesser => "tls",
        HirRounding::Prohibited => "proh",
    }
}

/// Synthesizes (once per module) and invokes a module-private `@__cobol_dec_*` helper function.
///
/// # Arguments
///
/// * `key` - Canonical helper descriptor.
/// * `args` - Caller SSA arguments.
/// * `res_tys` - Result SSA types of the helper function.
/// * `block` - Caller insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Mutable module lowering state owning `outlined_decimal_helpers`.
/// * `loc` - Caller source location.
pub(super) fn emit_call_outlined_decimal_helper<'ctx, 'b, 'e: 'b>(
    key: OutlinedDecimalHelperKey,
    args: &[Value<'ctx, 'b>],
    res_tys: &[Type<'ctx>],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let sym = key.symbol_name();
    if state.outlined_decimal_helpers.insert(sym.clone()) {
        let arg_tys: Vec<Type<'ctx>> = args.iter().map(ValueLike::r#type).collect();
        synthesize_outlined_decimal_helper_func(key, &sym, &arg_tys, res_tys, prog_ctx, state);
    }
    let raw = state.ctx.raw();
    let call_op = crate::ops::unwrap_built_op(
        OperationBuilder::new("cobol_dec.call", loc)
            .add_attributes(&[(
                Identifier::new(raw, "callee"),
                StringAttribute::new(raw, &sym).into(),
            )])
            .add_operands(args)
            .add_results(res_tys)
            .build(),
        loc,
    );
    let appended = block.append_operation(call_op);
    (0..res_tys.len())
        .map(|idx| {
            appended
                .result(idx)
                .map_or(prog_ctx.fallback_val, Value::from)
        })
        .collect()
}

/// Synthesizes a `func.func private @<sym>` definition for `key` and appends it to `state.module`.
///
/// # Arguments
///
/// * `key` - Canonical helper descriptor.
/// * `sym` - Mangled private function symbol name.
/// * `arg_tys` - Helper parameter types.
/// * `res_tys` - Helper return types.
/// * `prog_ctx` - Enclosing program lowering context supplying formatting/target metadata.
/// * `state` - Module lowering state receiving the `func.func` operation.
pub(super) fn synthesize_outlined_decimal_helper_func<'ctx>(
    key: OutlinedDecimalHelperKey,
    sym: &str,
    arg_tys: &[Type<'ctx>],
    res_tys: &[Type<'ctx>],
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, '_>,
    state: &ModuleLowerState<'_, 'ctx>,
) {
    let raw = state.ctx.raw();
    let uloc = state.ctx.unknown_location();
    let i32_ty: Type<'ctx> = IntegerType::new(raw, 32).into();
    let arg_sig: Vec<(Type<'ctx>, Location<'ctx>)> = arg_tys.iter().map(|&t| (t, uloc)).collect();
    let region = Region::new();
    {
        let entry_blk = region.append_block(Block::new(&arg_sig));
        let seed_op = arith::constant(raw, IntegerAttribute::new(i32_ty, 0).into(), uloc);
        let appended_seed = entry_blk.append_operation(seed_op);
        for seed_val in (0..1).filter_map(|i| appended_seed.result(i).ok().map(Value::from)) {
            let helper_ctx = prog_ctx.for_outlined_helper(&entry_blk, appended_seed, seed_val);
            let a0 = entry_blk.argument(0).map_or(seed_val, Value::from);
            let a1 = entry_blk.argument(1).map_or(seed_val, Value::from);
            let a2 = entry_blk.argument(2).map_or(seed_val, Value::from);
            let ret_vals = emit_outlined_decimal_helper_body(
                key,
                (a0, a1, a2),
                &entry_blk,
                &helper_ctx,
                state,
                uloc,
            );
            let _ignored = entry_blk.append_operation(func::r#return(&ret_vals, uloc));
        }
    }
    let fn_ty = FunctionType::new(raw, arg_tys, res_tys);
    let fallback_attr: Attribute<'ctx> = StringAttribute::new(raw, "noinline").into();
    let passthrough_arr = Attribute::parse(raw, "[\"noinline\"]").unwrap_or(fallback_attr);
    let passthrough_key = melior::active_llvm_toolchain_version().func_passthrough_attr_key();
    let fn_attrs = [
        (
            Identifier::new(raw, "sym_visibility"),
            StringAttribute::new(raw, "private").into(),
        ),
        (Identifier::new(raw, passthrough_key), passthrough_arr),
    ];
    let fn_op = func::func(
        raw,
        StringAttribute::new(raw, sym),
        TypeAttribute::new(fn_ty.into()),
        region,
        &fn_attrs,
        uloc,
    );
    let _ignored = state.module.body().append_operation(fn_op);
}

/// Selects `Bits64` (`<= 18` digits) or `Bits128` (`> 18` digits) for outlined codec helpers.
///
/// # Arguments
///
/// * `digits` - Declared storage `PICTURE` digit count.
pub(super) const fn codec_helper_width(digits: u8) -> FastNumericWidth {
    if digits <= 18 {
        FastNumericWidth::Bits64
    } else {
        FastNumericWidth::Bits128
    }
}

/// Emits the body of an outlined `PackPackedBcd` helper.
///
/// # Arguments
///
/// * `args` - `(mag_val, is_neg, dst_ptr)` entry-block parameter SSA values.
/// * `layout` - `(digits, sign_rule)` BCD layout parameters.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
pub(super) fn emit_outlined_pack_bcd_body<'ctx, 'b>(
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    layout: (DigitCount, PackedSignRule),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1, a2) = args;
    let (digits, sign_rule) = layout;
    let w = codec_helper_width(digits.get());
    let nibs = emit_extract_decimal_digits_i8(a0, w, digits.get(), block, helper_ctx, state, loc);
    emit_pack_nibbles_to_comp3(
        &Comp3PackSpec {
            nibbles_msb: &nibs,
            is_neg: a1,
            sign_rule,
            dst_ptr: a2,
        },
        block,
        helper_ctx,
        state,
        loc,
    );
    Vec::new()
}

/// Emits the body of an outlined `PackZonedDisplay` helper.
///
/// # Arguments
///
/// * `args` - `(mag_val, pack_neg, dst_ptr)` entry-block parameter SSA values.
/// * `layout` - `(digits, sign, dialect)` zoned display layout parameters.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
pub(super) fn emit_outlined_pack_zoned_body<'ctx, 'b>(
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    layout: (DigitCount, NumericSignSpec, OverpunchDialect),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1, a2) = args;
    let (digits, sign, dialect) = layout;
    let w = codec_helper_width(digits.get());
    let nibs = emit_extract_decimal_digits_i8(a0, w, digits.get(), block, helper_ctx, state, loc);
    emit_pack_nibbles_to_zoned_display(
        &ZonedDisplayPackSpec {
            nibbles_msb: &nibs,
            pack_neg: a1,
            sign,
            dialect,
            dst_ptr: a2,
        },
        block,
        helper_ctx,
        state,
        loc,
    );
    Vec::new()
}

/// Emits the body of an outlined `UdivRemPow10Rounded` helper.
///
/// # Arguments
///
/// * `args` - `(num_mag, true_neg)` entry-block parameter SSA values.
/// * `meta` - `(width, exp, rounding)` evaluation width, power-of-10 exponent, and ISO rounding mode.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
pub(super) fn emit_outlined_udiv_rem_pow10_body<'ctx, 'b>(
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    meta: (FastNumericWidth, u8, HirRounding),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1) = args;
    let (width, exp, rounding) = meta;
    let den = emit_pow10_const(exp, width, block, helper_ctx, state, loc);
    let (q_mag, r_mag) = if width == FastNumericWidth::Bits128 {
        emit_udiv_rem_u128_by_pow10(a0, exp, block, helper_ctx, state, loc)
    } else {
        emit_unsigned_div_rem_inline(a0, den, width, block, helper_ctx, state, loc)
    };
    let (rounded, proh) = emit_apply_iso_rounding(
        &IsoRoundingSpec {
            q_mag,
            r_mag,
            safe_den: den,
            true_neg: a1,
            rounding,
            width,
        },
        block,
        helper_ctx,
        state,
        loc,
    );
    vec![rounded, proh]
}

/// Emits the body of an outlined `TopDivRemRounded` helper.
///
/// # Arguments
///
/// * `args` - `(num_mag, safe_den, true_neg)` entry-block parameter SSA values.
/// * `meta` - `(width, rounding)` evaluation width and ISO rounding mode.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
pub(super) fn emit_outlined_top_div_rem_body<'ctx, 'b>(
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    meta: (FastNumericWidth, HirRounding),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1, a2) = args;
    let (width, rounding) = meta;
    let (q_mag, r_mag) = emit_unsigned_div_rem_inline(a0, a1, width, block, helper_ctx, state, loc);
    let (rounded, proh) = emit_apply_iso_rounding(
        &IsoRoundingSpec {
            q_mag,
            r_mag,
            safe_den: a1,
            true_neg: a2,
            rounding,
            width,
        },
        block,
        helper_ctx,
        state,
        loc,
    );
    vec![rounded, proh]
}

/// Emits the body of an outlined `UnpackPackedBcd` helper.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `layout` - `(byte_len, digits, sign_rule)` BCD layout parameters.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
pub(super) fn emit_outlined_unpack_bcd_body<'ctx, 'b>(
    ptr: Value<'ctx, 'b>,
    layout: (PackedByteLen, DigitCount, PackedSignRule),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (byte_len, digits, sign_rule) = layout;
    let spec = PackedBcdUnpackSpec {
        ptr,
        byte_len,
        digits,
        sign_rule,
    };
    vec![emit_unpack_comp3_to_int_inline(&spec, block, helper_ctx, state, loc).0]
}

/// Emits the body of an outlined `UnpackZonedDisplay` helper.
///
/// # Arguments
///
/// * `ptr` - Source storage pointer (`!llvm.ptr`).
/// * `layout` - `(digits, sign, dialect)` zoned display layout parameters.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
pub(super) fn emit_outlined_unpack_zoned_body<'ctx, 'b>(
    ptr: Value<'ctx, 'b>,
    layout: (DigitCount, NumericSignSpec, OverpunchDialect),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (digits, sign, dialect) = layout;
    let spec = ZonedDisplayUnpackSpec {
        ptr,
        digits,
        sign,
        dialect,
    };
    let (v, neg, _) = emit_unpack_zoned_display_inline(&spec, block, helper_ctx, state, loc);
    vec![v, neg]
}

/// Emits the body of an outlined `PackUnsignedAsciiZoned` helper.
///
/// # Arguments
///
/// * `args` - `(mag_val, dst_ptr)` entry-block parameter SSA values.
/// * `digits` - Declared decimal digit count.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
pub(super) fn emit_outlined_pack_uzoned_body<'ctx, 'b>(
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    digits: DigitCount,
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    let (a0, a1) = args;
    let w = codec_helper_width(digits.get());
    let nibs = emit_extract_decimal_digits_i8(a0, w, digits.get(), block, helper_ctx, state, loc);
    emit_pack_nibbles_to_unsigned_zoned_ascii(&nibs, a1, block, helper_ctx, state, loc);
    Vec::new()
}

/// Emits the body operations of a synthesized `@__cobol_dec_*` helper and returns its `func.return` operands.
///
/// # Arguments
///
/// * `key` - Canonical helper descriptor.
/// * `args` - `(arg0, arg1, arg2)` entry-block parameter SSA values.
/// * `block` - Helper function entry block.
/// * `helper_ctx` - Standalone `ProgramLowerCtx` bound to `block`.
/// * `state` - Module lowering state.
/// * `loc` - Unknown synthetic location.
pub(super) fn emit_outlined_decimal_helper_body<'ctx, 'b>(
    key: OutlinedDecimalHelperKey,
    args: (Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    helper_ctx: &ProgramLowerCtx<'_, 'ctx, 'b>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Vec<Value<'ctx, 'b>> {
    use OutlinedDecimalHelperKey as K;
    let (a0, a1, a2) = args;
    match key {
        K::UnpackPackedBcd {
            byte_len,
            digits,
            sign_rule,
        } => emit_outlined_unpack_bcd_body(
            a0,
            (byte_len, digits, sign_rule),
            block,
            helper_ctx,
            state,
            loc,
        ),
        K::PackPackedBcd { digits, sign_rule } => emit_outlined_pack_bcd_body(
            (a0, a1, a2),
            (digits, sign_rule),
            block,
            helper_ctx,
            state,
            loc,
        ),
        K::UnpackUnsignedAsciiZoned { byte_len } => {
            vec![
                emit_unpack_unsigned_zoned_ascii_inline(
                    a0, byte_len, block, helper_ctx, state, loc,
                )
                .0,
            ]
        }
        K::PackUnsignedAsciiZoned { digits } => {
            emit_outlined_pack_uzoned_body((a0, a1), digits, block, helper_ctx, state, loc)
        }
        K::UnpackZonedDisplay {
            digits,
            sign,
            dialect,
        } => emit_outlined_unpack_zoned_body(
            a0,
            (digits, sign, dialect),
            block,
            helper_ctx,
            state,
            loc,
        ),
        K::PackZonedDisplay {
            digits,
            sign,
            dialect,
        } => emit_outlined_pack_zoned_body(
            (a0, a1, a2),
            (digits, sign, dialect),
            block,
            helper_ctx,
            state,
            loc,
        ),
        K::UdivRemPow10Rounded {
            width,
            exp,
            rounding,
        } => emit_outlined_udiv_rem_pow10_body(
            (a0, a1),
            (width, exp, rounding),
            block,
            helper_ctx,
            state,
            loc,
        ),
        K::UremPow10U128 { exp } => {
            vec![emit_udiv_rem_u128_by_pow10(a0, exp, block, helper_ctx, state, loc).1]
        }
        K::TopDivRemRounded { width, rounding } => emit_outlined_top_div_rem_body(
            (a0, a1, a2),
            (width, rounding),
            block,
            helper_ctx,
            state,
            loc,
        ),
    }
}

/// Returns `true` when `tpl` (`1..=18` digits, `RetainZero`, `HasHardDigit`) can be formatted inline
/// via branchless 64-bit integer division and `simd128` vector byte stores without any runtime FFI call.
///
/// # Arguments
///
/// * `tpl` - Compiled [`FastNumericEditTemplate`].
#[must_use]
pub(crate) fn is_inline_simd_scatter_eligible(tpl: &FastNumericEditTemplate) -> bool {
    if tpl.digits.get() > 18
        || tpl.blank_zero != BlankZeroSpec::RetainZero
        || tpl.hard_digit != HardDigitPresence::HasHardDigit
    {
        return false;
    }
    if tpl.float_sym == FastFloatSymbol::None {
        return !tpl
            .slots
            .iter()
            .any(|s| matches!(s, FastEditSlotOp::FloatAnchor | FastEditSlotOp::FloatDigit));
    }
    // Verify floating positions form a single contiguous prefix exited by a significance-forcing slot.
    let mut phase = 0_u8;
    for &slot in &tpl.slots {
        match phase {
            0 => match slot {
                FastEditSlotOp::FloatAnchor => phase = 1,
                FastEditSlotOp::FixedSignPlus
                | FastEditSlotOp::FixedSignMinus
                | FastEditSlotOp::FixedCurrencyByte(_) => {}
                _ => return false,
            },
            1 => match slot {
                FastEditSlotOp::FloatDigit
                | FastEditSlotOp::GroupSep
                | FastEditSlotOp::InsertBlank
                | FastEditSlotOp::InsertZero
                | FastEditSlotOp::InsertSlash => {}
                FastEditSlotOp::DigitSlot
                | FastEditSlotOp::DecimalPoint
                | FastEditSlotOp::ImpliedDecimal => phase = 2,
                _ => return false,
            },
            _ => {
                if matches!(
                    slot,
                    FastEditSlotOp::FloatAnchor
                        | FastEditSlotOp::FloatDigit
                        | FastEditSlotOp::ZeroSuppress
                ) {
                    return false;
                }
            }
        }
    }
    phase == 2
}
