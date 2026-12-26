//! Milestone M19 (`SCREEN SECTION`, extended `DISPLAY`/`ACCEPT`, and `SET ... ATTRIBUTE`)
//! HIR-to-`cobol` MLIR lowering.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Submodule `adhoc_tui` of `lower_m19`.
mod adhoc_tui;
/// Submodule `screen_tree` of `lower_m19`.
mod screen_tree;

use crate::lower_from_hir::{ModuleLowerState, ProgramLowerCtx, emit_i32, emit_rt_call, finish_ok};
use crate::ops::RtDispatchTarget;
use coblang_common::Result;
use coblang_hir::{HirExpr, HirM19Stmt, HirPlace, HirScreenColorSpec, HirScreenOverrides, HirType};
use melior::ir::{Block, Value};

use self::screen_tree::{lower_accept_screen_stmt, lower_display_screen_stmt};

/// Bit `20` in `ScreenAttrFlags` (`ATTR_UPDATE`).
const ATTR_UPDATE_BIT: u32 = 1 << 20;

/// Inherited group attributes & colors threaded down a `HirScreenNodePlan` hierarchy.
#[derive(Clone)]
struct ScreenInheritEnv {
    /// Owning `screen_id`.
    screen_id: i32,
    /// Inherited `ScreenAttrFlags` bitmask.
    attr_bits: u32,
    /// Inherited foreground color.
    fg_color: HirScreenColorSpec,
    /// Inherited background color.
    bg_color: HirScreenColorSpec,
    /// Whether root `overrides` apply to the very first positioned item.
    root_overrides: Option<HirScreenOverrides>,
}

/// Pre-evaluated common coordinates, colors, and flags for staging a single elementary screen field.
#[derive(Clone, Copy)]
struct StagedFieldHeader<'ctx, 'b> {
    /// Owning `screen_id` (`-1` for ad-hoc items).
    sid_v: Value<'ctx, 'b>,
    /// Compact `AT` coordinate value (`-1` when omitted).
    at_v: Value<'ctx, 'b>,
    /// Digit width (`4` or `6`) of `at_v`.
    at_d: Value<'ctx, 'b>,
    /// `LINE` coordinate kind tag.
    lk: Value<'ctx, 'b>,
    /// `LINE` coordinate value.
    lv: Value<'ctx, 'b>,
    /// `COLUMN` coordinate kind tag.
    ck: Value<'ctx, 'b>,
    /// `COLUMN` coordinate value.
    cv: Value<'ctx, 'b>,
    /// Packed `ScreenAttrFlags` bitmask as `i32`.
    bits_v: Value<'ctx, 'b>,
    /// Foreground color code (`-1` default).
    fore_v: Value<'ctx, 'b>,
    /// Background color code (`-1` default).
    back_v: Value<'ctx, 'b>,
    /// Constant `0_i32`.
    z0_32: Value<'ctx, 'b>,
    /// Effective `ScreenAttrFlags` bitmask as `u32`.
    eff_bits: u32,
    /// `true` when explicit `NO UPDATE` was supplied on the statement root.
    force_no_update: bool,
}

/// Dispatches [`HirM19Stmt`] statements into `cobol` MLIR operations.
///
/// # Arguments
///
/// * `stmt` - Lowered M19 screen statement.
/// * `block` - Target MLIR insertion block.
/// * `prog_ctx` - Active program lowering context.
/// * `state` - Module lowering state.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError`] if MLIR op construction fails.
pub(crate) fn lower_m19_stmt<'ctx, 'b, 'e: 'b>(
    stmt: &HirM19Stmt,
    block: &'b Block<'ctx>,
    prog_ctx: &ProgramLowerCtx<'_, 'ctx, 'e>,
    state: &mut ModuleLowerState<'_, 'ctx>,
) -> Result<()> {
    match stmt {
        HirM19Stmt::SetScreenAttr {
            screen_id,
            on_bits,
            off_bits,
            span,
        } => {
            let loc = state.loc_or_unknown(*span);
            let sid_v = emit_i32(
                i32::try_from(*screen_id).unwrap_or(0),
                block,
                prog_ctx,
                state,
                loc,
            );
            let on_v = emit_i32(
                i32::from_ne_bytes(on_bits.to_ne_bytes()),
                block,
                prog_ctx,
                state,
                loc,
            );
            let off_v = emit_i32(
                i32::from_ne_bytes(off_bits.to_ne_bytes()),
                block,
                prog_ctx,
                state,
                loc,
            );
            let _ignored = emit_rt_call(
                RtDispatchTarget::ScreenSetAttr,
                &[sid_v, on_v, off_v],
                block,
                prog_ctx,
                state,
                loc,
            );
            finish_ok((), state)
        }
        HirM19Stmt::DisplayScreen {
            items,
            on_exception,
            not_on_exception,
            span,
        } => lower_display_screen_stmt(
            items,
            on_exception,
            not_on_exception,
            *span,
            block,
            prog_ctx,
            state,
        ),
        HirM19Stmt::AcceptScreen {
            screen_id,
            adhoc_place,
            overrides,
            on_exception,
            not_on_exception,
            span,
        } => lower_accept_screen_stmt(
            *screen_id,
            adhoc_place.as_ref(),
            overrides,
            (on_exception, not_on_exception),
            *span,
            block,
            (prog_ctx, state),
        ),
    }
}

/// Borrowed editable (`TO`, `USING`, or `FROM ... TO`) screen binding variants.
#[derive(Clone, Copy)]
enum EditableBinding<'a> {
    /// `TO <dst>` input-only binding (`(dst, width)`).
    ToPlace(&'a HirPlace, u16),
    /// `USING <target>` bidirectional binding (`(target, width, screen_ty)`).
    UsingPlace(&'a HirPlace, u16, &'a HirType),
    /// `FROM <src> TO <dst>` split binding (`(src, dst, width, screen_ty)`).
    FromAndTo(&'a HirExpr, &'a HirPlace, u16, &'a HirType),
}
