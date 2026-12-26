//! Cohesive `place_views` submodule for `lower_from_hir`.

use super::driver_ext_part2::emit_checked_subscript_dim;
use super::fast_moves::compute_dynamic_elem_len;
use super::{
    LoweredPlaceView, ModuleLowerState, ProgramLowerCtx, RefModBaseView, RefModBoundCheckReq,
    append_val, append_val_pair, dummy_place_view, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_storage_ptr, eval_expr_as_i64, eval_expr_as_i64_ok, finish_ok, keep_ok,
    resolve_span_or_unknown,
};
use crate::ops::{
    BoundsCheckMode, CobolRefModOp, CobolSubscriptOp, RtDispatchTarget, llvm_ptr_type,
};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::{DataItemId, DigitCount, LevelNumber, Result, ScaleFactor, SourceSpan};
use coblang_diag::{SourceMap, SymbolInterner};
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, ExceptionCheckMask, HirConstValue, HirDataItem, HirExpr,
    HirFigurative, HirOccursDim, HirOdoSlideMode, HirPlace, HirProgram, HirStorageSection, HirType,
    Signedness, TruncationPolicy,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm};
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Type, Value};

/// Checks special-register and dynamic-table place interceptors (`RETURN-CODE`, `WHEN-COMPILED`, M20, COBOL 2014).
///
/// # Arguments
///
/// * `place` - Resolved HIR place expression.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn try_lower_special_place_view<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Option<LoweredPlaceView<'ctx, 'b>> {
    if Some(place.item) == prog_ctx.return_code_item_id {
        let rc_res = lower_return_code_place_view(block, prog_ctx, state, loc);
        return Some(keep_ok(rc_res, dummy_place_view(prog_ctx), state));
    }
    if let Some(wc_view) = keep_ok(
        try_lower_when_compiled_place_view(place, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return Some(wc_view);
    }
    if let Some(m20_view) = keep_ok(
        crate::lower_m20::try_lower_m20_special_reg_view(place, block, prog_ctx, state, loc),
        None,
        state,
    ) {
        return Some(m20_view);
    }
    keep_ok(
        crate::lower_cobol2014::try_lower_dyntbl_place_view(place, block, prog_ctx, state, loc),
        None,
        state,
    )
}

/// Builds a [`LoweredPlaceView`] when `place` references the 16-byte `WHEN-COMPILED` special register.
///
/// # Arguments
///
/// * `place` - Candidate [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if EBCDIC transcoding, constant interning, or `refmod` lowering fails.
pub(super) fn try_lower_when_compiled_place_view<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Option<LoweredPlaceView<'ctx, 'b>>> {
    let is_when_compiled = prog_ctx
        .prog
        .data_items
        .get(place.item.as_u32() as usize)
        .is_some_and(|it| {
            it.section == HirStorageSection::SpecialRegister
                && it
                    .name
                    .and_then(|s| state.interner.resolve_canonical(s).ok())
                    == Some("WHEN-COMPILED")
        });
    if !is_when_compiled {
        return Ok(None);
    }
    let ascii = format_when_compiled_ascii();
    let payload: Vec<u8> = match prog_ctx.prog.formatting.internal_charset {
        coblang_hir::HirInternalCharset::Ebcdic => coblang_decimal::transcode_bytes(
            &ascii,
            coblang_decimal::Codepage::Iso8859_1,
            coblang_decimal::Codepage::Cp1140,
            coblang_decimal::UnmappedCharPolicy::Substitute('?'),
        )
        .unwrap_or_default(),
        coblang_hir::HirInternalCharset::Ascii => ascii.to_vec(),
    };
    let (mut ptr, mut len_i64) = emit_const_slice(&payload, block, prog_ctx, state, loc);
    if let Some(rm) = &place.refmod {
        let base_view = RefModBaseView {
            ptr,
            byte_len: len_i64,
        };
        let (sliced_ptr, sliced_len) = keep_ok(
            lower_place_refmod(place, rm, &base_view, block, prog_ctx, state, loc),
            (prog_ctx.fallback_val, prog_ctx.fallback_val),
            state,
        );
        ptr = sliced_ptr;
        len_i64 = sliced_len;
    }
    finish_ok(
        Some(LoweredPlaceView {
            ptr,
            len_i64,
            spec: make_runtime_field_spec(place.effective_ty.clone(), prog_ctx.prog.formatting),
            root_id: None,
        }),
        state,
    )
}

/// Formats the current UTC compile timestamp into the 16-byte `WHEN-COMPILED` layout (`MM/DD/YYhh.mm.ss`).
#[must_use]
pub(super) fn format_when_compiled_ascii() -> [u8; 16] {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) + 719_468;
    let rem = secs % 86_400;
    let era = days / 146_097;
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y_base = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let is_jan_feb = u64::from(mp >= 10);
    let month = mp + 3 - 12 * is_jan_feb;
    let year = (y_base + is_jan_feb) % 100;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    let d2 = |v: u64| -> (u8, u8) {
        (
            b'0' + u8::try_from((v / 10) % 10).unwrap_or(0),
            b'0' + u8::try_from(v % 10).unwrap_or(0),
        )
    };
    let (m0, m1) = d2(month);
    let (d0, d1) = d2(day);
    let (y0, y1) = d2(year);
    let (h0, h1) = d2(hour);
    let (mi0, mi1) = d2(min);
    let (s0, s1) = d2(sec);
    [
        m0, m1, b'/', d0, d1, b'/', y0, y1, h0, h1, b'.', mi0, mi1, b'.', s0, s1,
    ]
}

/// Builds a [`LoweredPlaceView`] pointing to the 4-byte `RETURN-CODE` special-register slot.
///
/// # Arguments
///
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if `DigitCount` validation or `cobol.field_view` emission fails.
pub(super) fn lower_return_code_place_view<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<LoweredPlaceView<'ctx, 'b>> {
    let rc_digits = if prog_ctx.prog.formatting.sign_convention
        == coblang_hir::HirSignConvention::IbmMainframe
    {
        DigitCount::try_new(4).unwrap_or(DigitCount::ONE)
    } else {
        DigitCount::try_new(9).unwrap_or(DigitCount::ONE)
    };
    let rc_ty = HirType::BinaryInt {
        byte_width: 4,
        digits: rc_digits,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::TruncateToPic,
    };
    let ptr = emit_storage_ptr(&prog_ctx.rc_slot_sym, 0, 4, block, prog_ctx, state, loc);
    let len_i64 = emit_i64(4, block, prog_ctx, state, loc);
    finish_ok(
        LoweredPlaceView {
            ptr,
            len_i64,
            spec: make_runtime_field_spec(rc_ty, prog_ctx.prog.formatting),
            root_id: None,
        },
        state,
    )
}

/// Emits the runtime `EC-BOUND-REF-MOD` diagnostic check (`RtDispatchTarget::CheckRefMod`).
///
/// # Arguments
///
/// * `req` - Pre-lowered reference-modification bound-check operands.
/// * `dyn_ec_rm` - Whether dynamic `EC-BOUND-REF-MOD` location arming is active.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_refmod_bound_check<'ctx, 'b, 'e: 'b>(
    req: &RefModBoundCheckReq<'_, 'ctx, 'b>,
    dyn_ec_rm: bool,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let diag_span = prog_ctx
        .cond_stmt_span
        .get()
        .filter(|s| s.file_id == req.place.span.file_id)
        .unwrap_or(req.place.span);
    let base_label = format_span_file_line(diag_span, state.source_map);
    let item_orig = req
        .hir_item
        .and_then(|it| it.name)
        .and_then(|sym| state.interner.resolve_original(sym).ok())
        .unwrap_or("?");
    let site_label = format!("{base_label}\t{item_orig}");
    let (loc_ptr, loc_len) = emit_const_slice(site_label.as_bytes(), block, prog_ctx, state, loc);
    let is_fatal = emit_i32(
        resolve_bound_fatal_code(
            req.place.check_mask,
            ExceptionCheckMask::BOUND_REF_MOD,
            prog_ctx,
        ),
        block,
        prog_ctx,
        state,
        loc,
    );
    let (has_len_val, len_arg_val) = req.opt_len_val.map_or_else(
        || {
            (
                emit_i32(0, block, prog_ctx, state, loc),
                emit_i64(0, block, prog_ctx, state, loc),
            )
        },
        |lv| {
            let has_code = if req
                .place
                .check_mask
                .contains(ExceptionCheckMask::REF_MOD_ZERO_OK)
            {
                2
            } else {
                1
            };
            (emit_i32(has_code, block, prog_ctx, state, loc), lv)
        },
    );
    let max_units = crate::lower_m17::compute_refmod_max_units(
        req.base_ty,
        req.base_byte_len,
        block,
        prog_ctx,
        state,
        loc,
    );
    if dyn_ec_rm {
        crate::lower_m13::emit_arm_stmt_location("", diag_span, block, prog_ctx, state, loc);
    }
    let _ignored = emit_rt_call(
        RtDispatchTarget::CheckRefMod,
        &[
            max_units,
            req.off_val,
            has_len_val,
            len_arg_val,
            is_fatal,
            loc_ptr,
            loc_len,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );
}

/// Lowers `place.refmod` into an optional `EC-BOUND-REF-MOD` check followed by `cobol.refmod`.
///
/// # Arguments
///
/// * `place` - Enclosing `HirPlace`.
/// * `rm` - `HirRefMod` slice specification.
/// * `base_view` - Un-sliced `RefModBaseView` (`ptr` + `byte_len`).
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates `CoblangError` if offset/length expression lowering or `cobol.refmod` construction fails.
pub(crate) fn lower_place_refmod<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    rm: &coblang_hir::HirRefMod,
    base_view: &RefModBaseView<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let hir_item = prog_ctx.prog.data_items.get(place.item.as_u32() as usize);
    let base_ty = hir_item.map_or(&place.effective_ty, |it| &it.ty);
    let check_rm = place.check_mask.contains(ExceptionCheckMask::BOUND_REF_MOD);
    let dyn_ec_rm = prog_ctx.has_ec_tracking;
    if !check_rm
        && !dyn_ec_rm
        && let Some((const_off_zb, const_len)) =
            try_const_in_bounds_sbcs_refmod(place, rm, base_ty, prog_ctx.prog, state.interner)
    {
        let sliced_ptr = if const_off_zb == 0 {
            base_view.ptr
        } else {
            let off_v = emit_i64(const_off_zb, block, prog_ctx, state, loc);
            let i8_ty: Type<'ctx> = IntegerType::new(state.ctx.raw(), 8).into();
            let ptr_ty = llvm_ptr_type(state.ctx);
            append_val(
                block,
                llvm::get_element_ptr_dynamic(
                    state.ctx.raw(),
                    base_view.ptr,
                    &[off_v],
                    i8_ty,
                    ptr_ty,
                    loc,
                ),
                base_view.ptr,
            )
        };
        let len_v = emit_i64(const_len, block, prog_ctx, state, loc);
        return Ok((sliced_ptr, len_v));
    }
    let off_val = eval_expr_as_i64_ok(&rm.offset, block, prog_ctx, state);
    let opt_len_val = rm
        .length
        .as_ref()
        .map(|le| eval_expr_as_i64_ok(le, block, prog_ctx, state));
    if check_rm || dyn_ec_rm {
        emit_refmod_bound_check(
            &RefModBoundCheckReq {
                place,
                hir_item,
                base_ty,
                base_byte_len: base_view.byte_len,
                off_val,
                opt_len_val,
            },
            dyn_ec_rm,
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    let bounds_mode = if check_rm || (dyn_ec_rm && prog_ctx.has_ec_declaratives) {
        BoundsCheckMode::Checked
    } else {
        BoundsCheckMode::Unchecked
    };
    let eff_opt_len = match (opt_len_val, base_ty) {
        (None, HirType::Utf8Chars { max_chars, .. }) => {
            let cap_plus_one = emit_i64(i64::from(*max_chars) + 1, block, prog_ctx, state, loc);
            Some(append_val(
                block,
                arith::subi(cap_plus_one, off_val, loc),
                prog_ctx.fallback_val,
            ))
        }
        (other, _) => other,
    };
    let rm_op = crate::ops::unwrap_built_op(
        CobolRefModOp {
            view_ptr: base_view.ptr,
            base_len: base_view.byte_len,
            one_based_offset: off_val,
            opt_char_len: eff_opt_len,
            char_width: crate::lower_m17::char_width_for_hir_type(base_ty),
            bounds_mode,
        }
        .build(state.ctx, loc),
        loc,
    );
    finish_ok(append_val_pair(block, rm_op, prog_ctx.fallback_val), state)
}

/// Returns `true` when `item` (`base_ty`) is a fixed-byte-length single-byte-character storage item
/// without dynamic `PIC L`, `ANY LENGTH`, or dynamic `OCCURS DEPENDING ON` group sizing.
///
/// # Arguments
///
/// * `item` - Target [`DataItemId`].
/// * `base_ty` - Un-sliced [`HirType`] of `item`.
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub(crate) fn is_static_sbcs_item(item: DataItemId, base_ty: &HirType, prog: &HirProgram) -> bool {
    crate::lower_m17::char_width_for_hir_type(base_ty) == crate::ops::CharByteWidth::SingleByte
        && !prog.pic_l_depending.contains_key(&item)
        && !prog
            .using_params
            .iter()
            .any(|p| p.item == item && p.length_mode == coblang_hir::HirParamLengthMode::AnyLength)
        && !matches!(
            base_ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
}

/// Evaluates `rm` to `(zero_based_byte_offset, byte_len)` when `place` is a static-length
/// single-byte-character (`SBCS`) item and `rm` is provably in-bounds at compile time.
///
/// # Arguments
///
/// * `place` - Enclosing [`HirPlace`].
/// * `rm` - Reference-modification specifier.
/// * `base_ty` - Un-sliced [`HirType`] of `place.item`.
/// * `prog` - Enclosing [`HirProgram`].
/// * `interner` - Symbol interner.
pub(super) fn try_const_in_bounds_sbcs_refmod(
    place: &HirPlace,
    rm: &coblang_hir::HirRefMod,
    base_ty: &HirType,
    prog: &HirProgram,
    interner: &SymbolInterner,
) -> Option<(i64, i64)> {
    if !is_static_sbcs_item(place.item, base_ty, prog) {
        return None;
    }
    let static_base_len = i64::from(base_ty.static_byte_size());
    let one_based = try_const_unscaled_i64(&rm.offset, interner)?;
    if one_based < 1 || one_based > static_base_len {
        return None;
    }
    let zero_based = one_based - 1;
    let eff_len = match &rm.length {
        Some(le) => try_const_unscaled_i64(le, interner)?,
        None => static_base_len - zero_based,
    };
    if eff_len < 1 || zero_based.saturating_add(eff_len) > static_base_len {
        return None;
    }
    Some((zero_based, eff_len))
}

/// Formats `span` into a `file:line` diagnostic location string.
///
/// # Arguments
///
/// * `span` - Source span.
/// * `source_map` - Compilation source map.
pub(super) fn format_span_file_line(span: SourceSpan, source_map: &SourceMap) -> String {
    let (file_path, line_no) = resolve_span_or_unknown(span, source_map);
    format!("{file_path}:{line_no}")
}

/// Evaluates a scalar [`DataItemId`] (such as an `OCCURS DEPENDING ON` object) as an `i64` SSA value.
///
/// # Arguments
///
/// * `item_id` - Target scalar [`DataItemId`].
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if span resolution or scalar place evaluation fails.
pub(super) fn eval_scalar_item_as_i64<'ctx, 'b, 'e: 'b>(
    item_id: DataItemId,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let loc = state.loc_or_unknown(span);
    let Some(odo_item) = prog_ctx.prog.data_items.get(item_id.as_u32() as usize) else {
        return finish_ok(emit_i64(0, block, prog_ctx, state, loc), state);
    };
    let odo_place = HirPlace {
        item: odo_item.id,
        static_offset: odo_item.byte_offset,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: odo_item.ty.clone(),
        check_mask: ExceptionCheckMask::NONE,
        span,
    };
    eval_expr_as_i64(&HirExpr::Place(odo_place), block, prog_ctx, state)
}

/// Computes the C-ABI `is_fatal` code (`1` fatal, `0` non-fatal, `-1` dynamic declarative, `-2` dynamic fatal)
/// for a bounds check site.
///
/// # Arguments
///
/// * `check_mask` - Static site [`ExceptionCheckMask`].
/// * `check_bit` - Category bit (`BOUND_SUBSCRIPT`, `BOUND_ODO`, or `BOUND_REF_MOD`).
/// * `prog_ctx` - Program lowering context.
#[must_use]
pub(super) const fn resolve_bound_fatal_code(
    check_mask: ExceptionCheckMask,
    check_bit: ExceptionCheckMask,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> i32 {
    if check_mask.contains(check_bit) {
        if check_mask.contains(ExceptionCheckMask::BOUND_FATAL) {
            1
        } else if prog_ctx.has_ec_declaratives {
            -1
        } else if prog_ctx.has_ec_tracking {
            -2
        } else {
            0
        }
    } else if prog_ctx.has_ec_tracking {
        if prog_ctx.has_ec_declaratives { -1 } else { -2 }
    } else {
        0
    }
}

/// Evaluates `dim.depending_on` if present, emitting `coblang_rt_check_odo` when `BOUND_ODO` is active.
///
/// # Arguments
///
/// * `dim_and_table` - `(dim, table_name)` pair for the ODO dimension.
/// * `check_mask` - Active [`ExceptionCheckMask`].
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if ODO item evaluation or runtime check dispatch fails.
pub(super) fn eval_odo_dim_checked<'ctx, 'b, 'e: 'b>(
    dim_and_table: (&HirOccursDim, &str),
    check_mask: ExceptionCheckMask,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    let (dim, table_name) = dim_and_table;
    let Some(odo_id) = dim.depending_on else {
        return Ok(None);
    };
    let loc = state.loc_or_unknown(span);
    let odo_val = keep_ok(
        eval_scalar_item_as_i64(odo_id, span, block, prog_ctx, state),
        prog_ctx.fallback_val,
        state,
    );
    let check_odo = check_mask.contains(ExceptionCheckMask::BOUND_ODO);
    if check_odo || prog_ctx.has_ec_tracking {
        let base_label = format_span_file_line(span, state.source_map);
        let odo_orig = prog_ctx
            .prog
            .data_items
            .get(odo_id.as_u32() as usize)
            .and_then(|it| it.name)
            .and_then(|sym| state.interner.resolve_original(sym).ok())
            .unwrap_or("?");
        let site_text = format!("{base_label}\t{odo_orig}\t{table_name}");
        let (loc_ptr, loc_len) =
            emit_const_slice(site_text.as_bytes(), block, prog_ctx, state, loc);
        let min_v = emit_i64(i64::from(dim.min), block, prog_ctx, state, loc);
        let max_v = emit_i64(i64::from(dim.max), block, prog_ctx, state, loc);
        let is_fatal = emit_i32(
            resolve_bound_fatal_code(check_mask, ExceptionCheckMask::BOUND_ODO, prog_ctx),
            block,
            prog_ctx,
            state,
            loc,
        );
        if prog_ctx.has_ec_tracking {
            crate::lower_m13::emit_arm_stmt_location("", span, block, prog_ctx, state, loc);
        }
        let _ignored = emit_rt_call(
            RtDispatchTarget::CheckOdo,
            &[odo_val, min_v, max_v, is_fatal, loc_ptr, loc_len],
            block,
            prog_ctx,
            state,
            loc,
        );
    }
    finish_ok(Some(odo_val), state)
}

/// Clamps `val` into `[0, max_u32]` as an `i64` SSA value so dynamic length calculations never underflow or overflow.
///
/// # Arguments
///
/// * `val` - Raw `i64` count value.
/// * `max_u32` - Upper bound.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn clamp_count_i64<'ctx, 'b, 'e: 'b>(
    val: Value<'ctx, 'b>,
    max_u32: u32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let raw = state.ctx.raw();
    let z64 = emit_i64(0, block, prog_ctx, state, loc);
    let max64 = emit_i64(i64::from(max_u32), block, prog_ctx, state, loc);
    let is_neg = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Slt, val, z64, loc),
        prog_ctx.fallback_val,
    );
    let non_neg = append_val(
        block,
        arith::select(is_neg, z64, val, loc),
        prog_ctx.fallback_val,
    );
    let is_over = append_val(
        block,
        arith::cmpi(raw, CmpiPredicate::Sgt, non_neg, max64, loc),
        prog_ctx.fallback_val,
    );
    append_val(
        block,
        arith::select(is_over, max64, non_neg, loc),
        prog_ctx.fallback_val,
    )
}

/// Lowers `place.subscripts`, emitting `EC-BOUND-ODO` / `EC-BOUND-SUBSCRIPT` checks and dynamic `ODOSLIDE` strides when active.
///
/// # Arguments
///
/// * `place` - Subscripted [`HirPlace`].
/// * `hir_item` - Resolved [`HirDataItem`] if available.
/// * `base_ptr` - Base storage pointer before subscripting.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if subscript expression evaluation, bounds checking, or `cobol.subscript` construction fails.
pub(super) fn lower_place_subscripts<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    hir_item: Option<&HirDataItem>,
    base_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let mut idx_vals = Vec::with_capacity(place.subscripts.len());
    let mut strides = Vec::with_capacity(place.subscripts.len());
    let mut last_odo_val: Option<Value<'ctx, 'b>> = None;
    let check_sub = place
        .check_mask
        .contains(ExceptionCheckMask::BOUND_SUBSCRIPT);
    let dyn_ec_sub = prog_ctx.has_ec_tracking;
    if !check_sub
        && !dyn_ec_sub
        && prog_ctx.prog.odo_slide != HirOdoSlideMode::SlideOffsets
        && !item_has_active_odo_dim(hir_item, place.subscripts.len())
    {
        return lower_static_unchecked_subscripts(place, base_ptr, block, prog_ctx, state, loc);
    }
    let item_orig = hir_item
        .and_then(|it| it.name)
        .and_then(|sym| state.interner.resolve_original(sym).ok())
        .unwrap_or("?");
    let diag_span = prog_ctx
        .cond_stmt_span
        .get()
        .filter(|s| s.file_id == place.span.file_id)
        .unwrap_or(place.span);
    let base_label_opt = if check_sub || dyn_ec_sub {
        Some(format_span_file_line(diag_span, state.source_map))
    } else {
        None
    };
    let is_fatal = emit_i32(
        resolve_bound_fatal_code(
            place.check_mask,
            ExceptionCheckMask::BOUND_SUBSCRIPT,
            prog_ctx,
        ),
        block,
        prog_ctx,
        state,
        loc,
    );

    for (dim_idx, (sub_expr, stride)) in place.subscripts.iter().enumerate() {
        let mut idx_val = eval_expr_as_i64_ok(sub_expr, block, prog_ctx, state);
        if let Some(dim) = hir_item.and_then(|it| it.dimensions.get(dim_idx)) {
            let (checked_idx, odo_opt) = lower_checked_place_dim(
                (dim, item_orig, base_label_opt.as_deref()),
                idx_val,
                is_fatal,
                (place, diag_span, loc),
                block,
                prog_ctx,
                state,
            );
            idx_val = checked_idx;
            if odo_opt.is_some() {
                last_odo_val = odo_opt;
            }
        }
        idx_vals.push(idx_val);
        strides.push(i32::try_from(*stride).unwrap_or(i32::MAX));
    }

    if prog_ctx.prog.odo_slide == HirOdoSlideMode::SlideOffsets
        && let Some(slid_ptr) = keep_ok(
            try_lower_slide_subscripts(
                hir_item, &idx_vals, base_ptr, place.span, block, prog_ctx, state,
            ),
            None,
            state,
        )
    {
        return Ok(slid_ptr);
    }

    let bounds_mode = if check_sub {
        BoundsCheckMode::Checked
    } else {
        BoundsCheckMode::Unchecked
    };
    let sub_op = crate::ops::unwrap_built_op(
        CobolSubscriptOp {
            base_ptr,
            indices: &idx_vals,
            strides: &strides,
            odo_limit: last_odo_val,
            bounds_mode,
        }
        .build(state.ctx, loc),
        loc,
    );
    finish_ok(append_val(block, sub_op, prog_ctx.fallback_val), state)
}

/// Evaluates one `OCCURS` dimension's ODO upper bound and optional `EC-BOUND-SUBSCRIPT` check.
///
/// # Arguments
///
/// * `dim_meta` - `(dim, item_orig, base_label_opt)` tuple.
/// * `idx_val` - Raw 1-based subscript `i64` SSA value.
/// * `is_fatal` - Fatal check flag (`i32`).
/// * `site` - `(place, diag_span, loc)` tuple.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(super) fn lower_checked_place_dim<'ctx, 'b, 'e: 'b>(
    dim_meta: (&HirOccursDim, &str, Option<&str>),
    mut idx_val: Value<'ctx, 'b>,
    is_fatal: Value<'ctx, 'b>,
    site: (&HirPlace, SourceSpan, Location<'ctx>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> (Value<'ctx, 'b>, Option<Value<'ctx, 'b>>) {
    let (dim, item_orig, base_label_opt) = dim_meta;
    let (place, diag_span, loc) = site;
    let max_static_only = place
        .check_mask
        .contains(ExceptionCheckMask::SUBSCRIPT_MAX_STATIC);
    let odo_opt = keep_ok(
        eval_odo_dim_checked(
            (dim, item_orig),
            place.check_mask,
            diag_span,
            block,
            prog_ctx,
            state,
        ),
        None,
        state,
    );
    if let Some(base_label) = base_label_opt {
        let sub_odo_opt = if max_static_only { None } else { odo_opt };
        let site_label = if sub_odo_opt.is_some() {
            format!("{base_label}\t{item_orig}\todo")
        } else {
            format!("{base_label}\t{item_orig}")
        };
        let (loc_ptr, loc_len) =
            emit_const_slice(site_label.as_bytes(), block, prog_ctx, state, loc);
        idx_val = keep_ok(
            emit_checked_subscript_dim(
                (idx_val, dim.max, sub_odo_opt),
                (is_fatal, loc_ptr, loc_len, place.span),
                block,
                prog_ctx,
                state,
                loc,
            ),
            prog_ctx.fallback_val,
            state,
        );
    }
    (idx_val, odo_opt)
}

/// Returns `true` if any of the first `sub_cnt` dimensions of `hir_item` specifies `OCCURS DEPENDING ON`.
///
/// # Arguments
///
/// * `hir_item` - Resolved [`HirDataItem`], if available.
/// * `sub_cnt` - Number of subscripts on the access site.
pub(super) fn item_has_active_odo_dim(hir_item: Option<&HirDataItem>, sub_cnt: usize) -> bool {
    hir_item.is_some_and(|it| {
        it.dimensions
            .iter()
            .take(sub_cnt)
            .any(|d| d.depending_on.is_some())
    })
}

/// Lowers static-stride `OCCURS` subscripts directly to folded constant offsets and `llvm.getelementptr`
/// when neither `DEPENDING ON`, `ODOSLIDE`, nor `EC-BOUND-SUBSCRIPT` checks are active.
///
/// # Arguments
///
/// * `place` - Subscripted [`HirPlace`].
/// * `base_ptr` - Base storage pointer before subscripting.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if dynamic subscript evaluation fails.
pub(super) fn lower_static_unchecked_subscripts<'ctx, 'b, 'e: 'b>(
    place: &HirPlace,
    base_ptr: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let mut const_byte_off: i64 = 0;
    let mut dyn_byte_off: Option<Value<'ctx, 'b>> = None;
    let one_64 = emit_i64(1, block, prog_ctx, state, loc);

    for (sub_expr, stride) in &place.subscripts {
        let stride_i64 = i64::from(*stride);
        if let Some(c_idx) = try_const_unscaled_i64(sub_expr, state.interner) {
            const_byte_off =
                const_byte_off.wrapping_add(c_idx.wrapping_sub(1).wrapping_mul(stride_i64));
        } else {
            let idx_val = eval_expr_as_i64_ok(sub_expr, block, prog_ctx, state);
            let zb = append_val(
                block,
                arith::subi(idx_val, one_64, loc),
                prog_ctx.fallback_val,
            );
            let scaled = if stride_i64 == 1 {
                zb
            } else {
                let s64 = emit_i64(stride_i64, block, prog_ctx, state, loc);
                append_val(block, arith::muli(zb, s64, loc), prog_ctx.fallback_val)
            };
            dyn_byte_off = Some(dyn_byte_off.map_or(scaled, |prev| {
                append_val(block, arith::addi(prev, scaled, loc), prog_ctx.fallback_val)
            }));
        }
    }

    let total_off = match (dyn_byte_off, const_byte_off) {
        (None, 0) => return Ok(base_ptr),
        (None, c_off) => emit_i64(c_off, block, prog_ctx, state, loc),
        (Some(d_off), 0) => d_off,
        (Some(d_off), c_off) => {
            let c_val = emit_i64(c_off, block, prog_ctx, state, loc);
            append_val(block, arith::addi(d_off, c_val, loc), prog_ctx.fallback_val)
        }
    };
    let raw = state.ctx.raw();
    let i8_ty = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let gep = llvm::get_element_ptr_dynamic(raw, base_ptr, &[total_off], i8_ty, ptr_ty, loc);
    finish_ok(append_val(block, gep, prog_ctx.fallback_val), state)
}

/// Extracts a compile-time unscaled `i64` constant from `expr` (`ZERO` or scale-`0` decimal literal).
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `interner` - Symbol interner resolving decimal text.
#[must_use]
pub(super) fn try_const_unscaled_i64(expr: &HirExpr, interner: &SymbolInterner) -> Option<i64> {
    match expr {
        HirExpr::Const {
            value: HirConstValue::Figurative(HirFigurative::Zero),
            ..
        } => Some(0),
        HirExpr::Const {
            value: HirConstValue::Decimal { text, scale, sign },
            ..
        } if scale.get() == 0 => {
            let trimmed = interner.resolve_original(*text).unwrap_or("").trim();
            let is_neg = *sign == coblang_hir::HirDecimalSign::Negative || trimmed.starts_with('-');
            let mag = trimmed.trim_start_matches(['+', '-']).parse::<i64>().ok()?;
            Some(if is_neg { -mag } else { mag })
        }
        _ => None,
    }
}

/// Lowers dynamic `ODOSLIDE` subscript strides when an ancestor dimension owns a dynamic ODO group.
///
/// # Arguments
///
/// * `item_opt` - Subscripted [`HirDataItem`], if resolved.
/// * `idx_vals` - Evaluated 1-based `i64` subscript values.
/// * `base_ptr` - Base storage pointer.
/// * `span` - Access site span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Propagates [`coblang_common::CoblangError`] if dynamic element stride calculation fails.
pub(super) fn try_lower_slide_subscripts<'ctx, 'b, 'e: 'b>(
    item_opt: Option<&HirDataItem>,
    idx_vals: &[Value<'ctx, 'b>],
    base_ptr: Value<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Option<Value<'ctx, 'b>>> {
    let dim_owners =
        item_opt.map_or_default(|it| collect_dimension_owner_items(it, &prog_ctx.prog.data_items));
    if !dim_owners.iter().any(|owner| {
        matches!(
            owner.ty,
            HirType::Group {
                odo_presence: DynamicOdoPresence::HasDynamicOdo,
                ..
            }
        )
    }) {
        return Ok(None);
    }
    let loc = state.loc_or_unknown(span);
    let raw = state.ctx.raw();
    let i8_ty = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let one64 = emit_i64(1, block, prog_ctx, state, loc);
    let mut cur_ptr = base_ptr;
    for (idx_val, owner) in idx_vals.iter().copied().zip(dim_owners.iter().copied()) {
        let dyn_stride = keep_ok(
            compute_dynamic_elem_len(
                owner,
                ExceptionCheckMask::NONE,
                span,
                block,
                prog_ctx,
                state,
            ),
            prog_ctx.fallback_val,
            state,
        );
        let zero_based = append_val(
            block,
            arith::subi(idx_val, one64, loc),
            prog_ctx.fallback_val,
        );
        let byte_delta = append_val(
            block,
            arith::muli(zero_based, dyn_stride, loc),
            prog_ctx.fallback_val,
        );
        let gep = llvm::get_element_ptr_dynamic(raw, cur_ptr, &[byte_delta], i8_ty, ptr_ty, loc);
        cur_ptr = append_val(block, gep, prog_ctx.fallback_val);
    }
    finish_ok(Some(cur_ptr), state)
}

/// Collects the ordered [`HirDataItem`] owners for each dimension inherited by `item` (outermost to innermost).
///
/// # Arguments
///
/// * `item` - Subscripted [`HirDataItem`].
/// * `all_items` - Program data item table.
pub(super) fn collect_dimension_owner_items<'a>(
    item: &'a HirDataItem,
    all_items: &'a [HirDataItem],
) -> Vec<&'a HirDataItem> {
    let mut chain = Vec::new();
    let mut cur_opt = Some(item);
    for _ in 0..all_items.len() {
        let Some(cur) = cur_opt else {
            break;
        };
        chain.push(cur);
        cur_opt = cur
            .parent
            .and_then(|pid| all_items.get(pid.as_u32() as usize));
    }
    chain.reverse();
    let mut owners = Vec::with_capacity(item.dimensions.len());
    let mut prev_depth = 0_usize;
    for anc in chain {
        if anc.dimensions.len() > prev_depth {
            for _ in prev_depth..anc.dimensions.len() {
                owners.push(anc);
            }
            prev_depth = anc.dimensions.len();
        }
    }
    owners
}

/// Collects direct primary (non-`REDEFINES`, non-`66`/`78`/`88`) children of `group_id`.
///
/// # Arguments
///
/// * `group_id` - Parent group [`DataItemId`].
/// * `all_items` - Program data item table.
pub(super) fn direct_primary_children(
    group_id: DataItemId,
    all_items: &[HirDataItem],
) -> Vec<&HirDataItem> {
    let start_idx = (group_id.as_u32() as usize).saturating_add(1);
    let mut out = Vec::new();
    for cand in all_items.get(start_idx..).unwrap_or(&[]) {
        if matches!(
            cand.level,
            LevelNumber::Condition88 | LevelNumber::Constant78 | LevelNumber::Renames66
        ) || (cand.level == LevelNumber::Independent77 && cand.ty == HirType::Index)
        {
            continue;
        }
        if cand.parent == Some(group_id) {
            if cand.redefines.is_none() {
                out.push(cand);
            }
        } else if matches!(
            cand.level,
            LevelNumber::Hierarchy(1) | LevelNumber::Independent77
        ) {
            break;
        }
    }
    out
}
