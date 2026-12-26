//! Cohesive `file_verbs` submodule for `lower_m14`.

use super::sort_merge_ops::{
    build_connector_wire_spec, emit_declarative_invocation, encode_inline_flags,
};
use super::{
    ConnectorSsaHandles, PostIoHandlers, SYNC_LINAGE, SYNC_REC_LEN, SYNC_REL_KEY, emit_eq_i32,
    emit_null_ptr, encode_decl_mask, eval_rel_key_i64, prog_has_runtime_location_tracking,
};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_const_slice, emit_i32, emit_i64,
    emit_rt_call, emit_size_error_branch, eval_expr_as_i64_ok, finish_ok, keep_ok, keep_unit,
    lower_place_view_ok,
};
use crate::lower_m10::store_i64_to_place;
use crate::ops::RtDispatchTarget;
use coblang_common::{DataItemId, FileConnectorId, Result, SourceSpan};
use coblang_decimal::EbcdicCodepage;
use coblang_hir::{
    ExceptionCheckMask, HirAdvancingSide, HirExpr, HirFileConnector, HirFileStartStmt,
    HirFileUnlockStmt, HirPlace, HirStartMode, HirStartRelation, HirType, HirWriteAdvancing,
};
use coblang_rt_core::fileio_wire::{
    POST_IO_CONTINUE, POST_IO_FATAL_ABORT, POST_IO_FIRE_AT_END, POST_IO_FIRE_AT_EOP,
    POST_IO_FIRE_INVALID_KEY, POST_IO_FIRE_NOT_AT_END, POST_IO_FIRE_NOT_AT_EOP,
    POST_IO_FIRE_NOT_INVALID_KEY, POST_IO_INVOKE_DECL_EXTEND, POST_IO_INVOKE_DECL_FILE,
    POST_IO_INVOKE_DECL_INPUT, POST_IO_INVOKE_DECL_IO, POST_IO_INVOKE_DECL_OUTPUT,
    WireKeyCollationOverride, append_wire_lock_batch_hint, encode_file_connector_spec_with_key_col,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, scf};
use melior::ir::block::BlockLike;
use melior::ir::{Block, Location, Region, RegionLike, Value};

/// Lowers `HirStmt::FileStart` (`START file [FIRST | LAST | KEY IS rel_op key] ...`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirFileStartStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if key place or handler lowering fails.
pub(crate) fn lower_file_start<'ctx, 'b, 'e: 'b>(
    stmt: &HirFileStartStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(stmt.span);
    let Some(fc) = prog_ctx.prog.files.get(stmt.file.as_u32() as usize) else {
        return finish_ok((), state);
    };
    let h = emit_connector_handles_for_verb("START", fc, stmt.span, block, prog_ctx, state, loc);
    let null_ptr = emit_null_ptr(block, prog_ctx, state, loc);
    let z64 = emit_i64(0, block, prog_ctx, state, loc);

    let (start_kind, key_idx, key_ptr, key_len) = match &stmt.mode {
        HirStartMode::First => (5_i32, 0_i32, null_ptr, z64),
        HirStartMode::Last => (6_i32, 0_i32, null_ptr, z64),
        HirStartMode::Relation {
            relation,
            key_index,
            key_place,
            key_length,
        } => {
            let sk = match relation {
                HirStartRelation::Equal => 0_i32,
                HirStartRelation::Greater => 1_i32,
                HirStartRelation::GreaterOrEqual => 2_i32,
                HirStartRelation::Less => 3_i32,
                HirStartRelation::LessOrEqual => 4_i32,
            };
            let (kp, mut kl) = key_place.as_ref().map_or((null_ptr, z64), |pl| {
                let pv = lower_place_view_ok(pl, block, prog_ctx, state);
                (pv.ptr, pv.len_i64)
            });
            if let Some(kl_expr) = key_length {
                kl = eval_expr_as_i64_ok(kl_expr, block, prog_ctx, state);
            }
            (sk, i32::from(*key_index), kp, kl)
        }
    };

    let rel_key_in = keep_ok(
        eval_rel_key_i64(fc, stmt.span, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let sk_v = emit_i32(start_kind, block, prog_ctx, state, loc);
    let ki_v = emit_i32(key_idx, block, prog_ctx, state, loc);
    let inl_v = emit_i32(
        encode_inline_flags(stmt.inline_presence, !stmt.not_on_invalid_key.is_empty()),
        block,
        prog_ctx,
        state,
        loc,
    );
    let dmask_v = emit_i32(encode_decl_mask(&stmt.decls), block, prog_ctx, state, loc);

    let rc = emit_rt_call(
        RtDispatchTarget::FileStart,
        &[
            h.spec_ptr,
            h.spec_len,
            h.rec_ptr,
            h.rec_max_len,
            sk_v,
            ki_v,
            key_ptr,
            key_len,
            rel_key_in,
            inl_v,
            h.status_ptr,
            dmask_v,
        ],
        block,
        prog_ctx,
        state,
        loc,
    );

    if fc.access_mode == coblang_hir::HirFileAccessMode::Sequential
        || matches!(stmt.mode, HirStartMode::First | HirStartMode::Last)
    {
        keep_unit(
            sync_connector_registers(fc, SYNC_REL_KEY, stmt.span, block, prog_ctx, state, loc),
            state,
        );
    }
    emit_post_io_dispatch(
        rc,
        (h.spec_ptr, h.spec_len),
        &PostIoHandlers::on_and_decls(&stmt.on_invalid_key, &stmt.not_on_invalid_key, &stmt.decls),
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Lowers `HirStmt::FileUnlock` (`UNLOCK file`).
///
/// # Arguments
///
/// * `stmt` - Resolved [`HirFileUnlockStmt`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if handle or declarative lowering fails.
pub(crate) fn lower_file_unlock<'ctx, 'b, 'e: 'b>(
    stmt: &HirFileUnlockStmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    let loc = state.loc_or_unknown(stmt.span);
    let Some(fc) = prog_ctx.prog.files.get(stmt.file.as_u32() as usize) else {
        return finish_ok((), state);
    };
    let h = emit_connector_handles_for_verb("UNLOCK", fc, stmt.span, block, prog_ctx, state, loc);
    let dmask_v = emit_i32(encode_decl_mask(&stmt.decls), block, prog_ctx, state, loc);
    let rc = emit_rt_call(
        RtDispatchTarget::FileUnlock,
        &[h.spec_ptr, h.spec_len, h.status_ptr, dmask_v],
        block,
        prog_ctx,
        state,
        loc,
    );
    emit_post_io_dispatch(
        rc,
        (h.spec_ptr, h.spec_len),
        &PostIoHandlers::decls_only(&stmt.decls),
        block,
        prog_ctx,
        state,
        loc,
    )
}

/// Emits `(spec_ptr, spec_len, rec_ptr, rec_max_len, status_ptr)` for `fc` with default `"I-O"` verb label.
///
/// # Arguments
///
/// * `fc` - Resolved [`HirFileConnector`].
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(crate) fn emit_connector_handles<'ctx, 'b, 'e: 'b>(
    fc: &HirFileConnector,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> ConnectorSsaHandles<'ctx, 'b> {
    emit_connector_handles_for_verb("I-O", fc, span, block, prog_ctx, state, loc)
}

/// Emits `(spec_ptr, spec_len, rec_ptr, rec_max_len, status_ptr)` for `fc`, arming `verb` location when `-debug` / `>>TURN` is active.
///
/// # Arguments
///
/// * `verb` - COBOL file verb label (`"OPEN"`, `"READ"`, `"WRITE"`, etc.).
/// * `fc` - Resolved [`HirFileConnector`].
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(super) fn emit_connector_handles_for_verb<'ctx, 'b, 'e: 'b>(
    verb: &str,
    fc: &HirFileConnector,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> ConnectorSsaHandles<'ctx, 'b> {
    if prog_has_runtime_location_tracking(prog_ctx.prog, state) {
        crate::lower_m13::emit_arm_stmt_location(verb, span, block, prog_ctx, state, loc);
    }
    let (wire, ext) = build_connector_wire_spec(fc, prog_ctx, state);
    let pk_ovr = lower_key_collation_override(
        fc.primary_collating_override,
        &fc.primary_key_items,
        prog_ctx,
    );
    let alt_ovrs: Vec<WireKeyCollationOverride> = fc
        .alternate_keys
        .iter()
        .map(|ak| lower_key_collation_override(ak.collating_override, &ak.key_items, prog_ctx))
        .collect();
    let mut wire_bytes = encode_file_connector_spec_with_key_col(&wire, &ext, &pk_ovr, &alt_ovrs);
    append_wire_lock_batch_hint(&mut wire_bytes, fc.lock_batch_hint);
    let (spec_ptr, spec_len) = emit_const_slice(&wire_bytes, block, prog_ctx, state, loc);

    let null_ptr = emit_null_ptr(block, prog_ctx, state, loc);
    let rec_ptr = fc
        .records
        .first()
        .and_then(|&rec0_id| simple_item_place(rec0_id, prog_ctx, span))
        .map_or(null_ptr, |rec0_pl| {
            lower_place_view_ok(&rec0_pl, block, prog_ctx, state).ptr
        });
    let rec_max_len = emit_i64(
        i64::from(fc.max_record_bytes.max(1)),
        block,
        prog_ctx,
        state,
        loc,
    );

    let status_ptr = fc
        .status_item
        .and_then(|st_id| simple_item_place(st_id, prog_ctx, span))
        .map_or(null_ptr, |st_pl| {
            lower_place_view_ok(&st_pl, block, prog_ctx, state).ptr
        });

    ConnectorSsaHandles {
        spec_ptr,
        spec_len,
        rec_ptr,
        rec_max_len,
        status_ptr,
    }
}

/// Maps a [`coblang_hir::HirKeyCollationOverride`] (or elementary binary key item) to its [`WireKeyCollationOverride`].
///
/// # Arguments
///
/// * `ovr` - Per-key HIR collation override.
/// * `key_items` - Resolved [`DataItemId`]s forming the key.
/// * `prog_ctx` - Program lowering context holding `alphabets` and `data_items`.
pub(super) fn lower_key_collation_override(
    ovr: coblang_hir::HirKeyCollationOverride,
    key_items: &[DataItemId],
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> WireKeyCollationOverride {
    match ovr {
        coblang_hir::HirKeyCollationOverride::InheritFile => {
            if let [kid] = key_items
                && let Some(kit) = prog_ctx.prog.data_items.get(kid.as_u32() as usize)
                && let HirType::BinaryInt { sign, endian, .. } = &kit.ty
            {
                let is_le = match endian {
                    coblang_hir::BinaryEndianness::BigEndian => false,
                    coblang_hir::BinaryEndianness::Native => {
                        !prog_ctx.target_endianness.is_big_endian()
                    }
                };
                return match (sign, is_le) {
                    (coblang_hir::Signedness::Unsigned, true) => {
                        WireKeyCollationOverride::BinaryUnsignedLe
                    }
                    (coblang_hir::Signedness::Signed, true) => {
                        WireKeyCollationOverride::BinarySignedLe
                    }
                    (coblang_hir::Signedness::Signed, false) => {
                        WireKeyCollationOverride::BinarySignedBe
                    }
                    (coblang_hir::Signedness::Unsigned, false) => {
                        WireKeyCollationOverride::InheritFile
                    }
                };
            }
            WireKeyCollationOverride::InheritFile
        }
        coblang_hir::HirKeyCollationOverride::NativeAscii => WireKeyCollationOverride::NativeAscii,
        coblang_hir::HirKeyCollationOverride::Ebcdic => {
            let mut arr = [0_u8; 256];
            for (i, slot) in arr.iter_mut().enumerate() {
                let b = u8::try_from(i).unwrap_or(0);
                *slot = EbcdicCodepage::Cp1140.ascii_to_ebcdic_byte(b);
            }
            WireKeyCollationOverride::CustomRanks(Box::new(arr))
        }
        coblang_hir::HirKeyCollationOverride::Alphabet(idx) => prog_ctx
            .prog
            .alphabets
            .get(idx)
            .map_or(WireKeyCollationOverride::InheritFile, |alpha| {
                let mut arr = [0_u8; 256];
                for (i, slot) in arr.iter_mut().enumerate() {
                    *slot = alpha.ranks.get(i).copied().unwrap_or(0);
                }
                WireKeyCollationOverride::CustomRanks(Box::new(arr))
            }),
    }
}

/// Emits a call to `coblang_rt_file_fh_fcd_ptr` or `coblang_rt_file_fh_keydef_ptr` for `$SET FCDREG`.
///
/// # Arguments
///
/// * `fc_id` - Target [`FileConnectorId`].
/// * `is_keydef` - `true` for `FH--KEYDEF`, `false` for `FH--FCD`.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on MLIR build failure.
pub(crate) fn emit_file_fh_reg_ptr<'ctx, 'b, 'e: 'b>(
    fc_id: FileConnectorId,
    is_keydef: bool,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let Some(fc) = prog_ctx.prog.files.get(fc_id.as_u32() as usize) else {
        return finish_ok(emit_null_ptr(block, prog_ctx, state, loc), state);
    };
    let h = emit_connector_handles_for_verb("FCDREG", fc, span, block, prog_ctx, state, loc);
    let target = if is_keydef {
        RtDispatchTarget::FileFhKeydefPtr
    } else {
        RtDispatchTarget::FileFhFcdPtr
    };
    finish_ok(
        emit_rt_call(
            target,
            &[h.spec_ptr, h.spec_len, h.rec_ptr],
            block,
            prog_ctx,
            state,
            loc,
        ),
        state,
    )
}

/// Evaluates [`HirWriteAdvancing`] into `(adv_kind_i32, adv_count_i64)`.
///
/// # Arguments
///
/// * `advancing` - HIR advancing specification.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>))` when validation, decoding, or execution fails.
pub(super) fn eval_write_advancing<'ctx, 'b, 'e: 'b>(
    advancing: &HirWriteAdvancing,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(i32, Value<'ctx, 'b>)> {
    match advancing {
        HirWriteAdvancing::Default => Ok((0_i32, emit_i64(0, block, prog_ctx, state, loc))),
        HirWriteAdvancing::Lines { side, count } => {
            let k = match side {
                HirAdvancingSide::Before => 1_i32,
                HirAdvancingSide::After => 2_i32,
            };
            let c = eval_expr_as_i64_ok(count, block, prog_ctx, state);
            Ok((k, c))
        }
        HirWriteAdvancing::Page { side } => {
            let k = match side {
                HirAdvancingSide::Before => 3_i32,
                HirAdvancingSide::After => 4_i32,
            };
            finish_ok((k, emit_i64(0, block, prog_ctx, state, loc)), state)
        }
    }
}

/// Evaluates the active write byte length for `fc` (`depending_on_item` if declared, else `default_len`).
///
/// # Arguments
///
/// * `fc` - Target [`HirFileConnector`].
/// * `default_len` - Record place static/ODO byte length (`i64`).
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if evaluating `depending_on_item` fails.
pub(crate) fn eval_active_write_len<'ctx, 'b, 'e: 'b>(
    fc: &HirFileConnector,
    default_len: Value<'ctx, 'b>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<Value<'ctx, 'b>> {
    let len_val = fc
        .depending_on_item
        .and_then(|dep_id| simple_item_place(dep_id, prog_ctx, span))
        .map_or(default_len, |dep_pl| {
            eval_expr_as_i64_ok(&HirExpr::Place(dep_pl), block, prog_ctx, state)
        });
    finish_ok(len_val, state)
}

/// Builds a [`HirPlace`] referencing an unsubscripted `DataItemId` in `prog_ctx`.
///
/// # Arguments
///
/// * `id` - Target [`DataItemId`].
/// * `prog_ctx` - Program lowering context.
/// * `span` - Source span.
pub(crate) fn simple_item_place(
    id: DataItemId,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    span: SourceSpan,
) -> Option<HirPlace> {
    let it = prog_ctx.prog.data_items.get(id.as_u32() as usize)?;
    Some(HirPlace {
        item: id,
        static_offset: it.byte_offset,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: it.ty.clone(),
        check_mask: ExceptionCheckMask::default(),
        span,
    })
}

/// Synchronizes staged `DEPENDING ON`, `RELATIVE KEY`, and `LINAGE-COUNTER` values into COBOL storage.
///
/// # Arguments
///
/// * `fc` - Target [`HirFileConnector`].
/// * `flags` - Bitmask of `SYNC_REC_LEN`, `SYNC_REL_KEY`, and `SYNC_LINAGE`.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] on MLIR build failure.
pub(crate) fn sync_connector_registers<'ctx, 'b, 'e: 'b>(
    fc: &HirFileConnector,
    flags: u8,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    if (flags & SYNC_REC_LEN) != 0
        && let Some(dep_pl) = fc
            .depending_on_item
            .and_then(|dep_id| simple_item_place(dep_id, prog_ctx, span))
    {
        let rec_len = emit_rt_call(
            RtDispatchTarget::FileLastRecLen,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        keep_unit(
            emit_cond_store_ge(rec_len, 0, &dep_pl, block, prog_ctx, state, loc),
            state,
        );
    }

    if (flags & SYNC_REL_KEY) != 0
        && let Some(rk_pl) = fc
            .relative_key_item
            .and_then(|rk_id| simple_item_place(rk_id, prog_ctx, span))
    {
        let rk_val = emit_rt_call(
            RtDispatchTarget::FileLastRelKey,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        keep_unit(
            emit_cond_store_ge(rk_val, 1, &rk_pl, block, prog_ctx, state, loc),
            state,
        );
    }

    if (flags & SYNC_LINAGE) != 0
        && let Some(lc_pl) = fc
            .linage
            .as_ref()
            .and_then(|lin| simple_item_place(lin.counter_item, prog_ctx, span))
    {
        let lc_val = emit_rt_call(
            RtDispatchTarget::FileLastLinageCounter,
            &[],
            block,
            prog_ctx,
            state,
            loc,
        );
        keep_unit(
            emit_cond_store_ge(lc_val, 1, &lc_pl, block, prog_ctx, state, loc),
            state,
        );
    }
    finish_ok((), state)
}

/// Emits `if val >= min_bound { store_i64_to_place(val, place) }`.
///
/// # Arguments
///
/// * `val` - Staged `i64` SSA value.
/// * `min_bound` - Minimum valid threshold (`0` or `1`).
/// * `place` - Destination COBOL [`HirPlace`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `store_i64_to_place` or a downstream fallible operation fails.
pub(super) fn emit_cond_store_ge<'ctx, 'b, 'e: 'b>(
    val: Value<'ctx, 'b>,
    min_bound: i64,
    place: &HirPlace,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let bound_v = emit_i64(min_bound, block, prog_ctx, state, loc);
    let cond = append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Sge, val, bound_v, loc),
        prog_ctx.fallback_val,
    );
    let then_reg = Region::new();
    let then_blk = then_reg.append_block(Block::new(&[]));
    keep_unit(
        store_i64_to_place(val, place, &then_blk, prog_ctx, state, loc),
        state,
    );
    let _ignored = then_blk.append_operation(scf::r#yield(&[], loc));
    let else_reg = Region::new();
    let else_blk = else_reg.append_block(Block::new(&[]));
    let _ignored = else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(cond, &[], then_reg, else_reg, loc));
    finish_ok((), state)
}

/// Emits structured post-I/O control flow (`INTO` moves, inline `AT END`/`INVALID KEY`/`EOP`, `DECLARATIVES`, and fatal abort).
///
/// # Arguments
///
/// * `rc` - `POST_IO_*` `i32` return value.
/// * `spec_slice` - `(spec_ptr, spec_len)` for fatal abort reporting.
/// * `handlers` - Inline statement branches and candidate 5-slot `HirFileDeclSet`.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if nested statement lowering fails.
pub(crate) fn emit_post_io_dispatch<'ctx, 'b, 'e: 'b>(
    rc: Value<'ctx, 'b>,
    spec_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    handlers: &PostIoHandlers<'_>,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let not_inv = POST_IO_FIRE_NOT_INVALID_KEY;

    if !handlers.into_moves.is_empty() {
        let c0 = emit_eq_i32(rc, POST_IO_CONTINUE, block, prog_ctx, state, loc);
        let c2 = emit_eq_i32(rc, POST_IO_FIRE_NOT_AT_END, block, prog_ctx, state, loc);
        let c4 = emit_eq_i32(rc, not_inv, block, prog_ctx, state, loc);
        let c02 = append_val(block, arith::ori(c0, c2, loc), prog_ctx.fallback_val);
        let is_ok = append_val(block, arith::ori(c02, c4, loc), prog_ctx.fallback_val);
        keep_unit(
            emit_size_error_branch(is_ok, handlers.into_moves, &[], loc, block, prog_ctx, state),
            state,
        );
    }

    if !handlers.on_stmts.is_empty() {
        let c1 = emit_eq_i32(rc, POST_IO_FIRE_AT_END, block, prog_ctx, state, loc);
        let c3 = emit_eq_i32(rc, POST_IO_FIRE_INVALID_KEY, block, prog_ctx, state, loc);
        let c5 = emit_eq_i32(rc, POST_IO_FIRE_AT_EOP, block, prog_ctx, state, loc);
        let c13 = append_val(block, arith::ori(c1, c3, loc), prog_ctx.fallback_val);
        let fire_on = append_val(block, arith::ori(c13, c5, loc), prog_ctx.fallback_val);
        state.last_emitted_stmt_trace = None;
        keep_unit(
            emit_size_error_branch(fire_on, handlers.on_stmts, &[], loc, block, prog_ctx, state),
            state,
        );
        state.last_emitted_stmt_trace = None;
    }

    if !handlers.not_on_stmts.is_empty() {
        let c2 = emit_eq_i32(rc, POST_IO_FIRE_NOT_AT_END, block, prog_ctx, state, loc);
        let c4 = emit_eq_i32(rc, not_inv, block, prog_ctx, state, loc);
        let c6 = emit_eq_i32(rc, POST_IO_FIRE_NOT_AT_EOP, block, prog_ctx, state, loc);
        let c24 = append_val(block, arith::ori(c2, c4, loc), prog_ctx.fallback_val);
        let fire_not = append_val(block, arith::ori(c24, c6, loc), prog_ctx.fallback_val);
        state.last_emitted_stmt_trace = None;
        keep_unit(
            emit_size_error_branch(
                fire_not,
                handlers.not_on_stmts,
                &[],
                loc,
                block,
                prog_ctx,
                state,
            ),
            state,
        );
        state.last_emitted_stmt_trace = None;
    }

    for (code, slot) in [
        (POST_IO_INVOKE_DECL_FILE, handlers.decls.on_file),
        (POST_IO_INVOKE_DECL_INPUT, handlers.decls.on_input),
        (POST_IO_INVOKE_DECL_OUTPUT, handlers.decls.on_output),
        (POST_IO_INVOKE_DECL_IO, handlers.decls.on_io),
        (POST_IO_INVOKE_DECL_EXTEND, handlers.decls.on_extend),
    ] {
        if let Some(dref) = slot {
            keep_unit(
                emit_declarative_invocation(rc, code, dref, block, prog_ctx, state, loc),
                state,
            );
        }
    }

    emit_post_io_fatal_and_ec_check(rc, spec_slice, block, prog_ctx, state, loc);
    finish_ok((), state)
}

/// Emits the fatal post-I/O abort check (`POST_IO_FATAL_ABORT`) and any active `EC-I-O` declarative check.
///
/// # Arguments
///
/// * `rc` - `POST_IO_*` `i32` return value.
/// * `spec_slice` - `(spec_ptr, spec_len)` for fatal abort reporting.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(super) fn emit_post_io_fatal_and_ec_check<'ctx, 'b, 'e: 'b>(
    rc: Value<'ctx, 'b>,
    spec_slice: (Value<'ctx, 'b>, Value<'ctx, 'b>),
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) {
    let is_fatal = emit_eq_i32(rc, POST_IO_FATAL_ABORT, block, prog_ctx, state, loc);
    let fatal_then = Region::new();
    let fatal_blk = fatal_then.append_block(Block::new(&[]));
    let _ignored = emit_rt_call(
        RtDispatchTarget::FileFatalAbort,
        &<[_; 2]>::from((spec_slice.0, spec_slice.1)),
        &fatal_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = fatal_blk.append_operation(scf::r#yield(&[], loc));
    let fatal_else = Region::new();
    let fatal_else_blk = fatal_else.append_block(Block::new(&[]));
    let _ignored = fatal_else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(is_fatal, &[], fatal_then, fatal_else, loc));
    if let Some(&m13_unit) = state.m13_units.get(&prog_ctx.prog.id)
        && !m13_unit.ec_declaratives.is_empty()
    {
        keep_unit(
            crate::lower_m13::lower_check_exception_stmt(
                &coblang_hir::HirCheckExceptionStmt {
                    location_sym: coblang_common::SymbolId::new(u32::MAX),
                    statement_sym: coblang_common::SymbolId::new(u32::MAX),
                    span: prog_ctx.prog.span,
                },
                Some(m13_unit),
                block,
                prog_ctx,
                state,
            ),
            state,
        );
    }
}
