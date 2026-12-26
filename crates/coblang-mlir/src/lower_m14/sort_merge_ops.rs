//! Cohesive `sort_merge_ops` submodule for `lower_m14`.

use super::{ABI_INLINE_HAS_NOT_ON, ABI_INLINE_HAS_ON, simple_item_place};
use crate::lower_from_hir::{
    ModuleLowerState, ProgramLowerCtx, append_val, emit_i32, emit_i64, emit_rt_call,
    eval_expr_as_i64, finish_ok, keep_ok, lower_place_view_allow_null_ok,
};
use crate::ops::{CobolPerformRangeOp, RtDispatchTarget, llvm_ptr_type};
use coblang_common::{DataItemId, Result, SourceSpan};
use coblang_decimal::EbcdicCodepage;
use coblang_hir::{
    DataCategory, HirAssignSpec, HirCloseDisposition, HirConnectorSharing, HirDeclRef, HirExpr,
    HirFileConnector, HirFileDeclSet, HirInlineClausePresence, HirLinageParam, HirOpenMode,
    HirOpenOption, HirReadLockPolicy, HirSignConvention, HirStmt, HirType,
};
use coblang_rt_core::fileio_wire::{
    DECL_MASK_EXTEND, DECL_MASK_FILE, DECL_MASK_INPUT, DECL_MASK_IO, DECL_MASK_OUTPUT,
    DynamicAssignStorageKind, FileConnectorWireExt, FileConnectorWireSpec, FileDialectProfile,
    WireAltKey, WireAssignKind, WireConnectorIdentity,
};
use melior::dialect::arith::CmpiPredicate;
use melior::dialect::{arith, llvm, scf};
use melior::ir::block::BlockLike;
use melior::ir::{Block, Location, Region, RegionLike, Value};

/// Emits `if rc == code { if decl_enter() != 0 { perform_range(dref); decl_leave(); } }`.
///
/// # Arguments
///
/// * `rc` - Post-I/O `i32` status action.
/// * `code` - Expected `POST_IO_INVOKE_DECL_*` constant.
/// * `dref` - Target [`HirDeclRef`].
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if `emit_rt_call` or a downstream fallible operation fails.
pub(super) fn emit_declarative_invocation<'ctx, 'b, 'e: 'b>(
    rc: Value<'ctx, 'b>,
    code: i32,
    dref: HirDeclRef,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<()> {
    let cond = emit_eq_i32(rc, code, block, prog_ctx, state, loc);
    let outer_then = Region::new();
    let outer_blk = outer_then.append_block(Block::new(&[]));

    let u_val = emit_i32(
        i32::from_ne_bytes(runtime_unit_key(dref.owner_unit, prog_ctx, state).to_ne_bytes()),
        &outer_blk,
        prog_ctx,
        state,
        loc,
    );
    let p_val = emit_i32(
        i32::try_from(dref.proc_start.as_u32()).unwrap_or(0),
        &outer_blk,
        prog_ctx,
        state,
        loc,
    );
    let entered = emit_rt_call(
        RtDispatchTarget::DeclEnter,
        &[u_val, p_val],
        &outer_blk,
        prog_ctx,
        state,
        loc,
    );
    let z0 = emit_i32(0, &outer_blk, prog_ctx, state, loc);
    let can_run = append_val(
        &outer_blk,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Ne, entered, z0, loc),
        prog_ctx.fallback_val,
    );

    let inner_then = Region::new();
    let inner_blk = inner_then.append_block(Block::new(&[]));
    let target_prog_opt = if dref.owner_unit == prog_ctx.prog.id {
        None
    } else {
        state
            .program_symbols
            .get(&dref.owner_unit)
            .map(|(canon, _)| canon.clone())
    };
    let pfm_op = crate::ops::unwrap_built_op(
        CobolPerformRangeOp {
            start_proc: dref.proc_start.as_u32(),
            end_proc: dref.proc_end.as_u32(),
        }
        .build_with_target_prog(target_prog_opt.as_deref(), state.ctx, loc),
        loc,
    );
    let _ignored = inner_blk.append_operation(pfm_op);
    let _ignored = emit_rt_call(
        RtDispatchTarget::DeclLeave,
        &[u_val, p_val],
        &inner_blk,
        prog_ctx,
        state,
        loc,
    );
    let _ignored = inner_blk.append_operation(scf::r#yield(&[], loc));

    let inner_else = Region::new();
    let inner_else_blk = inner_else.append_block(Block::new(&[]));
    let _ignored = inner_else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = outer_blk.append_operation(scf::r#if(can_run, &[], inner_then, inner_else, loc));
    let _ignored = outer_blk.append_operation(scf::r#yield(&[], loc));

    let outer_else = Region::new();
    let outer_else_blk = outer_else.append_block(Block::new(&[]));
    let _ignored = outer_else_blk.append_operation(scf::r#yield(&[], loc));
    let _ignored = block.append_operation(scf::r#if(cond, &[], outer_then, outer_else, loc));
    finish_ok((), state)
}

/// Derives a module-global 32-bit FNV-1a key for `owner_unit` from its canonical mangled symbol.
///
/// # Arguments
///
/// * `owner_unit` - Defining [`coblang_common::ProgramUnitId`].
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
pub(super) fn runtime_unit_key(
    owner_unit: coblang_common::ProgramUnitId,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
) -> u32 {
    let sym = state
        .program_symbols
        .get(&owner_unit)
        .map_or(prog_ctx.canon_sym.as_str(), |(c, _)| c.as_str());
    let mut hash = 0x811C_9DC5_u32;
    for &b in sym.as_bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash ^ owner_unit.as_u32()
}

/// Converts a [`HirFileConnector`] into its serializable [`FileConnectorWireSpec`] and [`FileConnectorWireExt`].
///
/// # Arguments
///
/// * `fc` - Resolved HIR file connector.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(super) fn build_connector_wire_spec(
    fc: &HirFileConnector,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
) -> (FileConnectorWireSpec, FileConnectorWireExt) {
    let identity = match &fc.sharing {
        HirConnectorSharing::UnitOwned {
            owner_unit,
            owner_fc,
        } => WireConnectorIdentity::UnitOwned {
            owner_unit: runtime_unit_key(*owner_unit, prog_ctx, state),
            owner_fc: owner_fc.as_u32(),
        },
        HirConnectorSharing::External { external_name } => {
            WireConnectorIdentity::External(external_name.clone())
        }
    };
    let file_name = String::from(state.interner.resolve_original(fc.name).unwrap_or("FILE"));
    let (assign, dyn_storage, dyn_var_name) = lower_wire_assign_spec(fc, prog_ctx, state);
    let relative_key_digits = fc
        .relative_key_item
        .and_then(|id| prog_ctx.prog.data_items.get(id.as_u32() as usize))
        .map_or(0, |it| extract_decimal_digits(&it.ty));
    let collating_ranks = match fc.collating_alphabet {
        Some(idx) if idx == usize::MAX - 1 => {
            let mut arr = [0_u8; 256];
            for (i, slot) in arr.iter_mut().enumerate() {
                let b = u8::try_from(i).unwrap_or(0);
                *slot = EbcdicCodepage::Cp1140.ascii_to_ebcdic_byte(b);
            }
            Some(arr)
        }
        Some(idx) => prog_ctx.prog.alphabets.get(idx).map(|alpha| {
            let mut arr = [0_u8; 256];
            for (i, slot) in arr.iter_mut().enumerate() {
                *slot = alpha.ranks.get(i).copied().unwrap_or(0);
            }
            arr
        }),
        None => None,
    };
    let dialect = match fc.file_format_override {
        coblang_hir::HirFileFormatOverride::MicroFocus => FileDialectProfile::MicroFocus,
        coblang_hir::HirFileFormatOverride::GcIsam => FileDialectProfile::GcIsam,
        coblang_hir::HirFileFormatOverride::Cobol74 => FileDialectProfile::Cobol74,
        coblang_hir::HirFileFormatOverride::DefaultDialect => {
            if prog_ctx.prog.formatting.sign_convention == HirSignConvention::MicroFocus {
                FileDialectProfile::MicroFocus
            } else if prog_ctx.prog.formatting.display_style
                == coblang_hir::HirDisplayStyle::IsoPicWidth
            {
                FileDialectProfile::IsoStandard
            } else {
                FileDialectProfile::GnuStandard
            }
        }
    };
    let primary_apply_collation = key_items_use_collation(&fc.primary_key_items, prog_ctx);
    let alt_apply_collation = fc
        .alternate_keys
        .iter()
        .map(|ak| key_items_use_collation(&ak.key_items, prog_ctx))
        .collect();
    let has_source_location = prog_has_runtime_location_tracking(prog_ctx.prog, state);

    (
        FileConnectorWireSpec {
            identity,
            file_name,
            organization: fc.organization,
            access_mode: fc.access_mode,
            optionality: fc.optionality,
            assign,
            record_format: fc.record_format,
            min_record_bytes: fc.min_record_bytes.max(1),
            max_record_bytes: fc.max_record_bytes.max(fc.min_record_bytes).max(1),
            relative_key_digits,
            lock_mode: fc.lock_mode,
            sharing_mode: fc.sharing_mode,
            padding_byte: fc.padding_byte,
            print_mode: fc.print_mode,
            collating_ranks,
            primary_key_segments: fc.primary_key_segments.clone(),
            alternate_keys: fc
                .alternate_keys
                .iter()
                .map(|ak| WireAltKey {
                    segments: ak.segments.clone(),
                    duplicates: ak.duplicates,
                    suppression: ak.suppression.clone(),
                })
                .collect(),
        },
        FileConnectorWireExt {
            dialect,
            dyn_storage,
            dyn_var_name,
            primary_apply_collation,
            alt_apply_collation,
            has_source_location,
        },
    )
}

/// Maps `fc.assign` into `(WireAssignKind, DynamicAssignStorageKind, Option<String>)`.
///
/// # Arguments
///
/// * `fc` - Resolved HIR file connector.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(super) fn lower_wire_assign_spec(
    fc: &HirFileConnector,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
) -> (WireAssignKind, DynamicAssignStorageKind, Option<String>) {
    match &fc.assign {
        HirAssignSpec::Literal(s) => s.strip_prefix("\x00UNSET_IMPLICIT:").map_or_else(
            || {
                (
                    WireAssignKind::Literal(s.clone()),
                    DynamicAssignStorageKind::None,
                    None,
                )
            },
            |var_name| {
                (
                    WireAssignKind::DynamicBuffer,
                    DynamicAssignStorageKind::UnsetImplicit,
                    Some(String::from(var_name)),
                )
            },
        ),
        HirAssignSpec::ExternalEnv(s) => (
            WireAssignKind::ExternalEnv(s.clone()),
            DynamicAssignStorageKind::None,
            None,
        ),
        HirAssignSpec::DynamicItem(did) => {
            let (st_kind, vname) = classify_dynamic_assign_item(*did, prog_ctx, state);
            (WireAssignKind::DynamicBuffer, st_kind, vname)
        }
        HirAssignSpec::EnvOrLiteral(s) => (
            WireAssignKind::EnvOrLiteral(s.clone()),
            DynamicAssignStorageKind::None,
            None,
        ),
        HirAssignSpec::DisplayDevice => (
            WireAssignKind::DisplayDevice,
            DynamicAssignStorageKind::None,
            None,
        ),
        HirAssignSpec::KeyboardDevice => (
            WireAssignKind::KeyboardDevice,
            DynamicAssignStorageKind::None,
            None,
        ),
    }
}

/// Determines the root storage class and original variable name of a dynamic `ASSIGN` [`DataItemId`].
///
/// # Arguments
///
/// * `did` - Target [`DataItemId`].
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
pub(super) fn classify_dynamic_assign_item(
    did: DataItemId,
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
    state: &ModuleLowerState<'_, '_>,
) -> (DynamicAssignStorageKind, Option<String>) {
    let Some(mut cur) = prog_ctx.prog.data_items.get(did.as_u32() as usize) else {
        return (DynamicAssignStorageKind::WorkingOrLocal, None);
    };
    let vname = cur
        .name
        .and_then(|s| state.interner.resolve_original(s).ok())
        .map(String::from);
    for _ in 0..64 {
        let Some(pitem) = cur
            .parent
            .and_then(|pid| prog_ctx.prog.data_items.get(pid.as_u32() as usize))
        else {
            break;
        };
        cur = pitem;
    }
    let kind = match cur.section {
        coblang_hir::HirStorageSection::BasedStorage => DynamicAssignStorageKind::Based,
        coblang_hir::HirStorageSection::Linkage => DynamicAssignStorageKind::Linkage,
        _ => DynamicAssignStorageKind::WorkingOrLocal,
    };
    (kind, vname)
}

/// Returns `true` when `key_items` uses character/group collation (`false` only for single elementary numeric keys).
///
/// # Arguments
///
/// * `key_items` - Resolved key [`DataItemId`]s.
/// * `prog_ctx` - Program lowering context.
pub(super) fn key_items_use_collation(
    key_items: &[DataItemId],
    prog_ctx: &ProgramLowerCtx<'_, '_, '_>,
) -> bool {
    let [kid] = key_items else {
        return true;
    };
    prog_ctx
        .prog
        .data_items
        .get(kid.as_u32() as usize)
        .is_none_or(|kit| {
            matches!(
                kit.ty.category(),
                DataCategory::Alphanumeric | DataCategory::Alphabetic | DataCategory::Group
            )
        })
}

/// Extracts the declared decimal digit capacity (`1..=38`) of a `RELATIVE KEY` [`HirType`] (`0` if unbounded `COMP-5`).
///
/// # Arguments
///
/// * `ty` - `RELATIVE KEY` HIR type.
pub(super) const fn extract_decimal_digits(ty: &HirType) -> u8 {
    match ty {
        HirType::ZonedDecimal { digits, .. } | HirType::PackedDecimal { digits, .. } => {
            digits.get()
        }
        HirType::BinaryInt {
            digits,
            trunc: coblang_hir::TruncationPolicy::TruncateToPic,
            ..
        } => digits.get(),
        _ => 0,
    }
}

/// Emits `(dyn_ptr, dyn_len)` for `HirAssignSpec::DynamicItem` (or `(null, 0)` otherwise),
/// propagating `NULL` pointers on unallocated `BASED`/`LINKAGE` roots without trapping before `OPEN`.
///
/// # Arguments
///
/// * `fc` - Target connector.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if dynamic `ASSIGN` place view lowering fails.
pub(crate) fn emit_dynamic_assign_slice<'ctx, 'b, 'e: 'b>(
    fc: &HirFileConnector,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<(Value<'ctx, 'b>, Value<'ctx, 'b>)> {
    let dyn_pl = match fc.assign {
        HirAssignSpec::DynamicItem(did) => simple_item_place(did, prog_ctx, span),
        _ => None,
    };
    if let Some(pl) = dyn_pl {
        let pv = lower_place_view_allow_null_ok(&pl, block, prog_ctx, state);
        Ok((pv.ptr, pv.len_i64))
    } else {
        finish_ok(
            (
                emit_null_ptr(block, prog_ctx, state, loc),
                emit_i64(0, block, prog_ctx, state, loc),
            ),
            state,
        )
    }
}

/// Evaluates `(body, footing, top, bottom)` `i64` operands for `LINAGE` at `OPEN`.
///
/// # Arguments
///
/// * `fc` - Target connector.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `Err(Value<'ctx, 'b>, Value<'ctx, 'b>, Value<'ctx, 'b>, ))` when validation, decoding, or execution fails.
pub(super) fn eval_linage_operands<'ctx, 'b, 'e: 'b>(
    fc: &HirFileConnector,
    span: SourceSpan,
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
    let z0 = emit_i64(0, block, prog_ctx, state, loc);
    let Some(lin) = &fc.linage else {
        return Ok((z0, z0, z0, z0));
    };
    let body = keep_ok(
        eval_one_linage_param(Some(lin.body), span, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let foot = keep_ok(
        eval_one_linage_param(lin.footing, span, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let top = keep_ok(
        eval_one_linage_param(lin.top, span, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    let bot = keep_ok(
        eval_one_linage_param(lin.bottom, span, block, prog_ctx, state, loc),
        prog_ctx.fallback_val,
        state,
    );
    finish_ok((body, foot, top, bot), state)
}

/// Evaluates an optional [`HirLinageParam`] to an `i64` SSA value (`0` if `None`).
///
/// # Arguments
///
/// * `param` - Optional `LINAGE` parameter.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
pub(super) fn eval_one_linage_param<'ctx, 'b, 'e: 'b>(
    param: Option<HirLinageParam>,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    match param {
        Some(HirLinageParam::Static(n)) => Ok(emit_i64(i64::from(n), block, prog_ctx, state, loc)),
        Some(HirLinageParam::Dynamic(did)) => {
            if let Some(pl) = simple_item_place(did, prog_ctx, span) {
                eval_expr_as_i64(&HirExpr::Place(pl), block, prog_ctx, state)
            } else {
                Ok(emit_i64(0, block, prog_ctx, state, loc))
            }
        }
        None => finish_ok(emit_i64(0, block, prog_ctx, state, loc), state),
    }
}

/// Evaluates `fc.relative_key_item` as an `i64` SSA value (`0` when absent).
///
/// # Arguments
///
/// * `fc` - Target connector.
/// * `span` - Source span.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if `RELATIVE KEY` integer evaluation fails.
pub(crate) fn eval_rel_key_i64<'ctx, 'b, 'e: 'b>(
    fc: &HirFileConnector,
    span: SourceSpan,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Result<Value<'ctx, 'b>> {
    if let Some(pl) = fc
        .relative_key_item
        .and_then(|rk_id| simple_item_place(rk_id, prog_ctx, span))
    {
        eval_expr_as_i64(&HirExpr::Place(pl), block, prog_ctx, state)
    } else {
        finish_ok(emit_i64(0, block, prog_ctx, state, loc), state)
    }
}

/// Emits `llvm.mlir.zero : !llvm.ptr`.
///
/// # Arguments
///
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(crate) fn emit_null_ptr<'ctx, 'b, 'e: 'b>(
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    append_val(
        block,
        llvm::zero(llvm_ptr_type(state.ctx), loc),
        prog_ctx.fallback_val,
    )
}

/// Emits `arith.cmpi eq, lhs, const_i32(rhs)`.
///
/// # Arguments
///
/// * `lhs` - `i32` value.
/// * `rhs` - `i32` constant.
/// * `block` - Target insertion block.
/// * `prog_ctx` - Program lowering context.
/// * `state` - Module lowering state.
/// * `loc` - MLIR location.
pub(crate) fn emit_eq_i32<'ctx, 'b, 'e: 'b>(
    lhs: Value<'ctx, 'b>,
    rhs: i32,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &ModuleLowerState<'_, 'ctx>,
    loc: Location<'ctx>,
) -> Value<'ctx, 'b> {
    let rv = emit_i32(rhs, block, prog_ctx, state, loc);
    append_val(
        block,
        arith::cmpi(state.ctx.raw(), CmpiPredicate::Eq, lhs, rv, loc),
        prog_ctx.fallback_val,
    )
}

/// Encodes [`HirFileDeclSet`] into a 5-bit `DECL_MASK_*` integer.
///
/// # Arguments
///
/// * `decls` - Candidate declarative bindings.
pub(crate) const fn encode_decl_mask(decls: &HirFileDeclSet) -> i32 {
    let mut m = 0_i32;
    if decls.on_file.is_some() {
        m |= DECL_MASK_FILE;
    }
    if decls.on_input.is_some() {
        m |= DECL_MASK_INPUT;
    }
    if decls.on_output.is_some() {
        m |= DECL_MASK_OUTPUT;
    }
    if decls.on_io.is_some() {
        m |= DECL_MASK_IO;
    }
    if decls.on_extend.is_some() {
        m |= DECL_MASK_EXTEND;
    }
    m
}

/// Encodes `(has_on, has_not_on)` into `ABI_INLINE_*` bitmask.
///
/// # Arguments
///
/// * `on_presence` - Presence of `ON` branch.
/// * `has_not_on` - Whether `NOT ON` branch is non-empty.
pub(super) const fn encode_inline_flags(
    on_presence: HirInlineClausePresence,
    has_not_on: bool,
) -> i32 {
    let mut f = match on_presence {
        HirInlineClausePresence::Absent => 0,
        HirInlineClausePresence::Present => ABI_INLINE_HAS_ON,
    };
    if has_not_on {
        f |= ABI_INLINE_HAS_NOT_ON;
    }
    f
}

/// Maps [`HirOpenMode`] to `0..=3`.
///
/// # Arguments
///
/// * `mode` - Open mode.
pub(super) const fn encode_open_mode(mode: HirOpenMode) -> i32 {
    match mode {
        HirOpenMode::Input => 0,
        HirOpenMode::Output => 1,
        HirOpenMode::Io => 2,
        HirOpenMode::Extend => 3,
    }
}

/// Maps [`HirOpenOption`] to `0..=7`.
///
/// # Arguments
///
/// * `opt` - Open option.
pub(super) const fn encode_open_option(opt: HirOpenOption) -> i32 {
    match opt {
        HirOpenOption::Standard => 0,
        HirOpenOption::WithNoRewind => 1,
        HirOpenOption::Reversed => 2,
        HirOpenOption::WithLock => 3,
        HirOpenOption::SharingAllOther => 4,
        HirOpenOption::SharingNoOther => 5,
        HirOpenOption::SharingReadOnly => 6,
        HirOpenOption::SortUsing => 7,
    }
}

/// Maps [`HirCloseDisposition`] to `0..=4`.
///
/// # Arguments
///
/// * `disp` - Close disposition.
pub(super) const fn encode_close_disp(disp: HirCloseDisposition) -> i32 {
    match disp {
        HirCloseDisposition::Standard => 0,
        HirCloseDisposition::WithLock => 1,
        HirCloseDisposition::WithNoRewind => 2,
        HirCloseDisposition::ReelUnit => 3,
        HirCloseDisposition::ReelUnitForRemoval => 4,
    }
}

/// Maps [`HirReadLockPolicy`] to `0..=5`.
///
/// # Arguments
///
/// * `pol` - Read lock policy.
pub(super) const fn encode_read_lock(pol: HirReadLockPolicy) -> i32 {
    match pol {
        HirReadLockPolicy::Default => 0,
        HirReadLockPolicy::WithLock => 1,
        HirReadLockPolicy::WithKeptLock => 2,
        HirReadLockPolicy::WithNoLock => 3,
        HirReadLockPolicy::IgnoreLock => 4,
        HirReadLockPolicy::AdvancingOnLock => 5,
    }
}

/// Returns `true` when `-debug`, `-fec=...`, `>>TURN`, or `EC-*` declaratives are active on `prog`.
///
/// # Arguments
///
/// * `prog` - Enclosing [`coblang_hir::HirProgram`].
/// * `state` - Module lowering state.
pub(crate) fn prog_has_runtime_location_tracking(
    prog: &coblang_hir::HirProgram,
    state: &ModuleLowerState<'_, '_>,
) -> bool {
    if state.m13_units.get(&prog.id).is_some_and(|spec| {
        !spec.ec_declaratives.is_empty()
            || !spec.file_debug_hooks.is_empty()
            || spec.debugging_mode == coblang_hir::HirDebugCompileMode::WithDebuggingMode
    }) {
        return true;
    }
    let has_active_turn = |s: &HirStmt| {
        matches!(s, HirStmt::CheckException(_) | HirStmt::SetTurn(_))
            && !matches!(s, HirStmt::SetTurn(turn) if turn.mode == coblang_hir::HirTurnMode::Off)
    };
    if prog.entry_statements.iter().any(has_active_turn) {
        return true;
    }
    prog.procedures
        .iter()
        .any(|p| p.statements.iter().any(has_active_turn))
}
