//! Cohesive `inspect_and_transform` submodule for `lower_m10`.

use super::FastStringPiece;
use super::string_unstring::{
    can_emit_fast_counter_add, emit_fast_counter_add, emit_inline_memcpy,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_spec_slice, emit_storage_ptr, finish_ok, is_static_sbcs_item, keep_ok,
    lower_place_view_ok,
};
use crate::ops::{RtDispatchTarget, llvm_ptr_type};
use crate::storage_init::make_runtime_field_spec;
use coblang_common::{DataItemId, DigitCount, Result, ScaleFactor};
use coblang_diag::SourceMap;
use coblang_hir::{
    BinaryEndianness, DynamicOdoPresence, HirAcceptSourceKind, HirConstValue, HirEnvTargetKind,
    HirExpr, HirInspectQualifier, HirInspectSpec, HirPlace, HirProgram, HirStringDelim,
    HirStringSpec, HirType, JustifiedSpec, NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_pic::InspectDirection;
use coblang_rt_core::{
    accept_env::{EnvDisplayTarget, RuntimeAcceptSource},
    field_ops::DecimalArithOp,
    m10_staging::InspectMatchKind,
};
use melior::dialect::{arith, llvm};
use melior::ir::attribute::IntegerAttribute;
use melior::ir::block::BlockLike;
use melior::ir::r#type::IntegerType;
use melior::ir::{Block, Location, Type, Value};

/// Adds a signed `i64` delta onto `place` (`place = place + delta`) inline or via `DecimalEvalStack`.
///
/// # Arguments
///
/// * `delta_i64` - `i64` increment to add.
/// * `place` - Counter/tally integer place.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `lower_place_view`, `emit_spec_slice` or a downstream fallible operation fails.
pub(super) fn add_i64_delta_to_place<'ctx, 'b, 'e: 'b>(
    delta_i64: Value<'ctx, 'b>,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if !prog_ctx.has_ec_tracking && can_emit_fast_counter_add(place) {
        return emit_fast_counter_add(delta_i64, place, block, prog_ctx, state, loc);
    }
    let pv = lower_place_view_ok(place, block, prog_ctx, state);
    let (dst_sp_p, dst_sp_l) = emit_spec_slice(&pv.spec, block, prog_ctx, state, loc);
    let (scr_ptr, eight, scr_sp_p, scr_sp_l) = keep_ok(
        stage_i64_scratch(delta_i64, block, prog_ctx, state, loc),
        (
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
            prog_ctx.fallback_val,
        ),
        state,
    );
    let add_op = emit_i32(
        DecimalArithOp::Add.to_abi_code(),
        block,
        prog_ctx,
        state,
        loc,
    );
    let z0 = emit_i32(0, block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(RtDispatchTarget::DecBegin, &[], block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &[pv.ptr, pv.len_i64, dst_sp_p, dst_sp_l],
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecPushField,
        &<[_; 4]>::from((scr_ptr, eight, scr_sp_p, scr_sp_l)),
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecBinop,
        &[add_op],
        block,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = emit_rt_call(
        RtDispatchTarget::DecStore,
        &[pv.ptr, pv.len_i64, dst_sp_p, dst_sp_l, z0, z0, z0],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Writes `val_i64` into `prog_ctx.idx_scratch_sym` and returns `(scratch_ptr, 8_i64, spec_ptr, spec_len)`.
///
/// # Arguments
///
/// * `val_i64` - `i64` SSA value to write.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>, ))` when validation, decoding, or execution fails.
pub(super) fn stage_i64_scratch<'ctx, 'b, 'e: 'b>(
    val_i64: Value<'ctx, 'b>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
    Value<'ctx, 'b>,
)> {
    let scr_ptr = emit_storage_ptr(&prog_ctx.idx_scratch_sym, 0, 8, block, prog_ctx, state, loc);
    let _ignored = block.append_operation(llvm::store(
        state.ctx.raw(),
        val_i64,
        scr_ptr,
        loc,
        llvm::LoadStoreOptions::new(),
    ));
    let scr_ty = HirType::BinaryInt {
        byte_width: 8,
        digits: DigitCount::try_new(18).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        endian: BinaryEndianness::Native,
        trunc: TruncationPolicy::FullBinaryRange,
    };
    let scr_spec = make_runtime_field_spec(scr_ty, prog_ctx.prog.formatting);
    let (sp_p, sp_l) = emit_spec_slice(&scr_spec, block, prog_ctx, state, loc);
    let eight = emit_i64(8, block, prog_ctx, state, loc);
    finish_ok((scr_ptr, eight, sp_p, sp_l), state)
}

/// Maps [`HirEnvTargetKind`] to [`EnvDisplayTarget`].
///
/// # Arguments
///
/// * `target` - HIR environment target kind.
pub(super) const fn map_env_target(target: HirEnvTargetKind) -> EnvDisplayTarget {
    match target {
        HirEnvTargetKind::EnvironmentName => EnvDisplayTarget::EnvironmentName,
        HirEnvTargetKind::EnvironmentValue => EnvDisplayTarget::EnvironmentValue,
        HirEnvTargetKind::ArgumentNumber => EnvDisplayTarget::ArgumentNumber,
        HirEnvTargetKind::CommandLine => EnvDisplayTarget::CommandLine,
    }
}

/// Maps [`HirAcceptSourceKind`] to [`RuntimeAcceptSource`].
///
/// # Arguments
///
/// * `src` - HIR accept source kind.
pub(super) const fn map_accept_source(src: HirAcceptSourceKind) -> RuntimeAcceptSource {
    match src {
        HirAcceptSourceKind::ConsoleLine => RuntimeAcceptSource::ConsoleLine,
        HirAcceptSourceKind::DateYymmdd => RuntimeAcceptSource::DateYymmdd,
        HirAcceptSourceKind::DateYyyymmdd => RuntimeAcceptSource::DateYyyymmdd,
        HirAcceptSourceKind::DayYyddd => RuntimeAcceptSource::DayYyddd,
        HirAcceptSourceKind::DayYyyyddd => RuntimeAcceptSource::DayYyyyddd,
        HirAcceptSourceKind::DayOfWeek => RuntimeAcceptSource::DayOfWeek,
        HirAcceptSourceKind::TimeStandard8 => RuntimeAcceptSource::TimeStandard8,
        HirAcceptSourceKind::TimeAcu12 => RuntimeAcceptSource::TimeAcu12,
        HirAcceptSourceKind::MicrosecondTime12 => RuntimeAcceptSource::MicrosecondTime12,
        HirAcceptSourceKind::ArgumentNumber => RuntimeAcceptSource::ArgumentNumber,
        HirAcceptSourceKind::ArgumentValue => RuntimeAcceptSource::ArgumentValue,
        HirAcceptSourceKind::CommandLine => RuntimeAcceptSource::CommandLine,
        HirAcceptSourceKind::EnvironmentName => RuntimeAcceptSource::EnvironmentName,
        HirAcceptSourceKind::EnvironmentValue => RuntimeAcceptSource::EnvironmentValue,
        HirAcceptSourceKind::OperatorStopPrompt => RuntimeAcceptSource::OperatorStopPrompt,
    }
}

/// Emits an `InspSetWin(is_before = 2, op_kind = dir)` call configuring active [`InspectDirection`].
///
/// # Arguments
///
/// * `dir` - [`InspectDirection`] to stage for the upcoming `InspExec` or `InspConvert`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_const_slice`, `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_inspect_direction<'ctx, 'b, 'e: 'b>(
    dir: InspectDirection,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let (empty_p, zero_l) = emit_const_slice(&[], block, prog_ctx, state, loc);
    let edge_v = emit_i32(2, block, prog_ctx, state, loc);
    let kind_v = emit_i32(dir.to_abi_code(), block, prog_ctx, state, loc);
    let _ignored = emit_rt_call(
        RtDispatchTarget::InspSetWin,
        &[edge_v, kind_v, empty_p, zero_l, empty_p, zero_l],
        block,
        prog_ctx,
        state,
        loc,
    );
    finish_ok((), state)
}

/// Detects whether an `INSPECT` statement specified `BACKWARD` (`INSPECT BACKWARD target` or
/// `INSPECT target BACKWARD`) from `source_map`.
///
/// # Arguments
///
/// * `spec` - Resolved [`HirInspectSpec`].
/// * `source_map` - Compilation [`SourceMap`].
#[must_use]
pub fn is_inspect_backward_in_source(spec: &HirInspectSpec, source_map: &SourceMap) -> bool {
    let Ok(file) = source_map.get_file(spec.span.file_id) else {
        return false;
    };
    let content = file.content();
    let stmt_start = spec.span.start.as_u32() as usize;
    let stmt_end = (spec
        .span
        .start
        .as_u32()
        .saturating_add(spec.span.len.as_u32()) as usize)
        .min(content.len());
    if spec.target.span.file_id == spec.span.file_id {
        let tgt_start = (spec.target.span.start.as_u32() as usize).min(stmt_end);
        let tgt_end = (spec
            .target
            .span
            .start
            .as_u32()
            .saturating_add(spec.target.span.len.as_u32()) as usize)
            .min(stmt_end);
        if let Some(prefix) = content.get(stmt_start..tgt_start)
            && cobol_header_words(prefix)
                .into_iter()
                .skip(1)
                .any(|w| w.eq_ignore_ascii_case("BACKWARD"))
        {
            return true;
        }
        if let Some(suffix) = content.get(tgt_end..stmt_end)
            && cobol_header_words(suffix)
                .last()
                .is_some_and(|w| w.eq_ignore_ascii_case("BACKWARD"))
        {
            return true;
        }
        return false;
    }
    content.get(stmt_start..stmt_end).is_some_and(|s| {
        cobol_header_words(s)
            .iter()
            .any(|w| w.eq_ignore_ascii_case("BACKWARD"))
    })
}

/// Extracts uppercase-comparable COBOL identifier words up to the first `TALLYING`, `REPLACING`,
/// `CONVERTING`, or string quote, skipping `*>` inline comments and punctuation.
///
/// # Arguments
///
/// * `slice` - Source text slice inside an `INSPECT` header.
pub(super) fn cobol_header_words(slice: &str) -> Vec<&str> {
    let mut words = Vec::new();
    for line in slice.lines() {
        let trimmed_comment = line.split("*>").next().unwrap_or(line);
        for token in
            trimmed_comment.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        {
            if token.is_empty() {
                continue;
            }
            if token.eq_ignore_ascii_case("TALLYING")
                || token.eq_ignore_ascii_case("REPLACING")
                || token.eq_ignore_ascii_case("CONVERTING")
            {
                return words;
            }
            words.push(token);
        }
    }
    words
}

/// Maps [`HirInspectQualifier`] to [`InspectMatchKind`], restoring the true source `LEADING`/`TRAILING`
///
/// qualifier when `is_backward` is `true` (undoing `coblang-syntax`'s `orient_inspect_qualifier` swap so
/// `coblang-pic` applies backward `LEADING`/`TRAILING` within the resolved `BEFORE`/`AFTER` window).
///
/// # Arguments
///
/// * `qual` - HIR inspect qualifier.
/// * `is_backward` - `true` when `INSPECT ... BACKWARD` is active.
pub(super) const fn map_inspect_qual_with_dir(
    qual: HirInspectQualifier,
    is_backward: bool,
) -> InspectMatchKind {
    match (qual, is_backward) {
        (HirInspectQualifier::Characters, _) => InspectMatchKind::Characters,
        (HirInspectQualifier::All, _) => InspectMatchKind::All,
        (HirInspectQualifier::First, _) => InspectMatchKind::First,
        (HirInspectQualifier::Leading, false) | (HirInspectQualifier::Trailing, true) => {
            InspectMatchKind::Leading
        }
        (HirInspectQualifier::Trailing, false) | (HirInspectQualifier::Leading, true) => {
            InspectMatchKind::Trailing
        }
    }
}

impl FastStringPiece<'_> {
    /// Static byte length of this `DELIMITED BY SIZE` piece.
    #[must_use]
    pub(super) const fn byte_len(&self) -> usize {
        match self {
            Self::ConstBytes(b) => b.len(),
            Self::StaticPlace(_, n) => *n,
        }
    }
}

/// Resolves the primary storage root [`DataItemId`] owning `place` when backed by addressable storage.
///
/// # Arguments
///
/// * `place` - Candidate [`HirPlace`].
/// * `prog_ctx` - Program lowering context.
#[must_use]
pub(super) fn resolve_place_root_id(
    place: &HirPlace,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> Option<DataItemId> {
    prog_ctx
        .storage
        .items
        .get(place.item.as_u32() as usize)
        .and_then(Option::as_ref)
        .map(|s| s.root_id)
}

/// Returns the un-sliced base [`HirType`] of `place` in `prog`.
///
/// # Arguments
///
/// * `place` - Candidate [`HirPlace`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub(super) fn base_hir_type_of<'a>(place: &'a HirPlace, prog: &'a HirProgram) -> &'a HirType {
    prog.data_items
        .get(place.item.as_u32() as usize)
        .map_or(&place.effective_ty, |it| &it.ty)
}

/// Returns `true` when `ty` is a plain left-justified `Alphanumeric`, `Alphabetic`, or static `Group`.
///
/// # Arguments
///
/// * `ty` - Candidate [`HirType`].
#[must_use]
pub(super) const fn is_plain_left_alpha_or_static_group(ty: &HirType) -> bool {
    matches!(
        ty,
        HirType::Alphanumeric {
            justified: JustifiedSpec::Left,
            ..
        } | HirType::Alphabetic {
            justified: JustifiedSpec::Left,
            ..
        } | HirType::Group {
            odo_presence: DynamicOdoPresence::StaticSize,
            ..
        }
    )
}

/// Returns `true` when `ty` is a single-byte character or display item without an embedded zoned overpunch sign.
///
/// # Arguments
///
/// * `ty` - Candidate [`HirType`].
#[must_use]
pub(super) const fn is_raw_sbcs_source_type(ty: &HirType) -> bool {
    matches!(
        ty,
        HirType::Alphanumeric { .. }
            | HirType::Alphabetic { .. }
            | HirType::AlphanumericEdited { .. }
            | HirType::NumericEdited { .. }
            | HirType::Group {
                odo_presence: DynamicOdoPresence::StaticSize,
                ..
            }
            | HirType::ZonedDecimal {
                sign: NumericSignSpec::Unsigned
                    | NumericSignSpec::SeparateLeading
                    | NumericSignSpec::SeparateTrailing,
                ..
            }
    )
}

/// Resolves `expr` to a single compile-time byte when `expr` is a 1-byte literal or 1-byte figurative constant.
///
/// # Arguments
///
/// * `expr` - Candidate [`HirExpr`].
/// * `prog` - Enclosing [`HirProgram`].
#[must_use]
pub(super) fn try_const_single_byte_expr(expr: &HirExpr, prog: &HirProgram) -> Option<u8> {
    match expr {
        HirExpr::Const {
            value: HirConstValue::Bytes(b),
            ..
        } if b.len() == 1 => b.first().copied(),
        HirExpr::Const {
            value: HirConstValue::Figurative(fig),
            ..
        } => crate::lower_m17::figurative_single_byte_for_program_m17(fig, prog, false),
        _ => None,
    }
}

/// Classifies all `DELIMITED BY SIZE` pieces of `spec` when eligible for inline copy lowering,
/// returning `(pieces, dst_byte_len, total_src_byte_len)`.
///
/// # Arguments
///
/// * `spec` - Resolved `HirStringSpec`.
/// * `prog_ctx` - Program lowering context.
pub(super) fn classify_fast_string_pieces<'a>(
    spec: &'a HirStringSpec,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> Option<(Vec<FastStringPiece<'a>>, usize, usize)> {
    let into_base_ty = base_hir_type_of(&spec.into, prog_ctx.prog);
    if prog_ctx.has_ec_tracking
        || spec.pointer.is_some()
        || spec.into.refmod.is_some()
        || !is_plain_left_alpha_or_static_group(&spec.into.effective_ty)
        || !is_static_sbcs_item(spec.into.item, into_base_ty, prog_ctx.prog)
    {
        return None;
    }
    let dst_root = resolve_place_root_id(&spec.into, prog_ctx);
    let dst_len = (spec.into.effective_ty.static_byte_size() as usize).max(1);
    let mut classified = Vec::with_capacity(spec.pieces.len());
    let mut total_src_len = 0_usize;

    for (src_expr, delim) in &spec.pieces {
        let HirStringDelim::Size = delim else {
            return None;
        };
        let piece = match src_expr {
            HirExpr::Const {
                value: HirConstValue::Bytes(b),
                ..
            } => FastStringPiece::ConstBytes(b.clone()),
            HirExpr::Const {
                value: HirConstValue::Figurative(fig),
                ..
            } => {
                let b = crate::lower_m17::figurative_single_byte_for_program_m17(
                    fig,
                    prog_ctx.prog,
                    false,
                )?;
                FastStringPiece::ConstBytes(vec![b])
            }
            HirExpr::Place(sp) => {
                let src_base_ty = base_hir_type_of(sp, prog_ctx.prog);
                let non_alias = resolve_place_root_id(sp, prog_ctx)
                    .zip(dst_root)
                    .is_some_and(|(sr, dr)| sr != dr);
                if sp.refmod.is_some()
                    || !non_alias
                    || !is_raw_sbcs_source_type(&sp.effective_ty)
                    || !is_static_sbcs_item(sp.item, src_base_ty, prog_ctx.prog)
                {
                    return None;
                }
                let p_len = (sp.effective_ty.static_byte_size() as usize).max(1);
                FastStringPiece::StaticPlace(sp, p_len)
            }
            _ => return None,
        };
        total_src_len = total_src_len.saturating_add(piece.byte_len());
        classified.push(piece);
    }
    Some((classified, dst_len, total_src_len))
}

/// Emits clamped `i8` stores and `llvm.intr.memcpy` operations for classified `STRING` pieces.
///
/// # Arguments
///
/// * `into_ptr` - Destination base `!llvm.ptr`.
/// * `dst_len` - Static byte capacity of the destination buffer.
/// * `classified` - Validated `FastStringPiece` slice.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - Source location.
pub(super) fn emit_fast_string_copies<'ctx, 'b, 'e: 'b>(
    into_ptr: Value<'ctx, 'b>,
    dst_len: usize,
    classified: &[FastStringPiece<'_>],
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let raw = state.ctx.raw();
    let i8_ty: Type<'ctx> = IntegerType::new(raw, 8).into();
    let ptr_ty = llvm_ptr_type(state.ctx);
    let mut cursor_off = 0_usize;

    for piece in classified {
        let copy_len = piece.byte_len().min(dst_len - cursor_off);
        if copy_len == 0 {
            continue;
        }
        let dst_ptr = if cursor_off == 0 {
            into_ptr
        } else {
            let off_v = emit_i64(
                i64::try_from(cursor_off).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            append_val(
                block,
                llvm::get_element_ptr_dynamic(raw, into_ptr, &[off_v], i8_ty, ptr_ty, loc),
                into_ptr,
            )
        };
        match piece {
            FastStringPiece::ConstBytes(bytes) if copy_len == 1 => {
                let b0 = i64::from(bytes.first().copied().unwrap_or(b' '));
                let b_val = append_val(
                    block,
                    arith::constant(raw, IntegerAttribute::new(i8_ty, b0).into(), loc),
                    prog_ctx.fallback_val,
                );
                let _ignored = block.append_operation(llvm::store(
                    raw,
                    b_val,
                    dst_ptr,
                    loc,
                    llvm::LoadStoreOptions::new(),
                ));
            }
            FastStringPiece::ConstBytes(bytes) => {
                let prefix = bytes.get(..copy_len).unwrap_or(bytes.as_slice());
                let (src_ptr, len_v) = emit_const_slice(prefix, block, prog_ctx, state, loc);
                emit_inline_memcpy(dst_ptr, src_ptr, len_v, block, state, loc);
            }
            FastStringPiece::StaticPlace(sp, _) => {
                let src_pv = lower_place_view_ok(sp, block, prog_ctx, state);
                let len_v = emit_i64(
                    i64::try_from(copy_len).unwrap_or(0),
                    block,
                    prog_ctx,
                    state,
                    loc,
                );
                emit_inline_memcpy(dst_ptr, src_pv.ptr, len_v, block, state, loc);
            }
        }
        cursor_off += copy_len;
    }
}
