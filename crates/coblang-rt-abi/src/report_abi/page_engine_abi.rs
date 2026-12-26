//! Cohesive `page_engine_abi` submodule for `report_abi`.

use super::schema_and_controls_abi::{
    lossy_string_from_raw, slice_from_raw, with_report_table, with_report_table_mut,
};
use super::{
    ActiveRenderLine, ManagedReport, ReportFlags, ReportPhase, RtGroupConfig, RtLineSpec,
    RtNextGroup,
};
use coblang_decimal::FixedDecimal;
use coblang_report::{PageLimits, ReportGroupKind, ReportLifecycleState};
use coblang_rt_core::field_ops::{RuntimeMoveSourceKind, runtime_execute_move};

/// Queries `AFTER NEW` break status (`u16::MAX` = `PAGE`, `0..controls.len()` = control index).
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `ctrl_or_page` - Control index or `0xFFFF` (`u16::MAX`) for `PAGE`.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI predicate for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_report_check_after_new(report_id: u32, ctrl_or_page: u32) -> i32 {
    with_report_table(|tbl| {
        let Some(rep) = tbl.get(&report_id) else {
            return 0;
        };
        if ctrl_or_page >= u32::from(u16::MAX) {
            i32::from(rep.flags.has(ReportFlags::AFTER_NEW_PAGE) || rep.emitted_line_on_page == 0)
        } else {
            let idx = usize::try_from(ctrl_or_page).unwrap_or(0);
            i32::from(rep.after_new_controls.get(idx).copied().unwrap_or(false))
        }
    })
}

/// Formats `SUM` counter `sum_idx` into a live COBOL field buffer (used both to sync named `SUM`
/// counters into Working-Storage before `PRESENT WHEN`/`USE BEFORE REPORTING` and to render `SUM` items).
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `sum_idx` - Zero-based `SUM` counter index.
/// * `dst_ptr` - Destination COBOL buffer pointer.
/// * `dst_len` - Destination byte length.
/// * `dst_spec_ptr` - Serialized destination `RuntimeFieldSpec` pointer.
/// * `dst_spec_len` - Byte length of `dst_spec_ptr`.
///
/// # Safety
///
/// `dst_ptr` must be writable for `dst_len` bytes and `dst_spec_ptr` readable for `dst_spec_len` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI formatter for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_sync_sum_field(
    report_id: u32,
    sum_idx: u32,
    dst_ptr: *mut u8,
    dst_len: usize,
    dst_spec_ptr: *const u8,
    dst_spec_len: usize,
) {
    let val = with_report_table(|tbl| {
        let idx = usize::try_from(sum_idx).unwrap_or(0);
        tbl.get(&report_id)
            .and_then(|rep| rep.sum_values.get(idx))
            .copied()
            .unwrap_or(FixedDecimal::ZERO)
    });
    if dst_ptr.is_null() || dst_len == 0 || dst_spec_ptr.is_null() || dst_spec_len == 0 {
        return;
    }
    let ascii = val.to_string();
    // SAFETY: Caller guarantees non-aliasing static `dst_spec_ptr` and writable `dst_ptr`.
    let dst_spec = unsafe { core::slice::from_raw_parts(dst_spec_ptr, dst_spec_len) };
    // SAFETY: Caller guarantees `[dst_ptr..dst_ptr + dst_len)` is writable.
    let dst_slice = unsafe { core::slice::from_raw_parts_mut(dst_ptr, dst_len) };
    let _ignored = runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        ascii.as_bytes(),
        &[],
        dst_slice,
        dst_spec,
    );
}

/// Reports the root `PRESENT WHEN` / `AFTER NEW` gate outcome for the current `pending_group`.
/// Returns `1` if MLIR should now run `COLLECT_LINES`, or `0` if the group is skipped.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `is_present` - Non-zero when the group is visible.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_report_submit_gate(report_id: u32, is_present: i32) -> i32 {
    if is_present == 0 {
        return 0;
    }
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return 0;
        };
        rep.collected_specs.clear();
        1
    })
}

/// Appends a visible line positioning spec during Pass A (`COLLECT_LINES`).
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `line_kind` - `1=Absolute, 2=Relative, 3=OnNextPage`.
/// * `line_val` - Line number or relative offset.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_report_collect_line_spec(
    report_id: u32,
    line_kind: u32,
    line_val: u32,
) {
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return;
        };
        let spec = match line_kind {
            1 => RtLineSpec::Absolute(line_val.max(1)),
            3 => RtLineSpec::OnNextPage(line_val.max(1)),
            _ => RtLineSpec::Relative(line_val),
        };
        rep.collected_specs.push(spec);
    });
}

/// Resolves pagination for a paged body group (`CH`/`DE`/`CF`).
///
/// # Arguments
///
/// * `rep` - Active [`ManagedReport`].
/// * `g_idx` - Group index being collected.
/// * `grp` - Cloned group configuration.
/// * `lim` - Validated [`PageLimits`].
pub(super) fn finish_collect_paged_body(
    rep: &mut ManagedReport,
    g_idx: usize,
    grp: &RtGroupConfig,
    lim: PageLimits,
) {
    let fresh = rep.flags.has(ReportFlags::PENDING_FRESH_PAGE);
    if rep.flags.has(ReportFlags::DEFERRED_NEXT_PAGE) {
        queue_overflow_break_and_retry(rep, g_idx);
        return;
    }
    if !rep.flags.has(ReportFlags::PH_PRESENTED_ON_PAGE) {
        let heading_groups = rep.find_all_groups(ReportGroupKind::PageHeading);
        if !heading_groups.is_empty() {
            rep.flags.set_to(ReportFlags::PH_PRESENTED_ON_PAGE, true);
            rep.queue.push_front(ReportPhase::BeginGroup {
                group_idx: g_idx,
                on_fresh_page: fresh,
            });
            for &ph_idx in heading_groups.iter().rev() {
                rep.queue.push_front(ReportPhase::BeginGroup {
                    group_idx: ph_idx,
                    on_fresh_page: true,
                });
            }
            return;
        }
    }

    let ceiling = lim.last_detail();
    let fit = resolve_targets_for_specs(
        &rep.collected_specs,
        rep.line_counter,
        Some(lim.first_detail()),
        None,
        fresh || !rep.flags.has(ReportFlags::BODY_EMITTED_ON_PAGE),
    )
    .filter(|t| t.last().copied().unwrap_or(0) <= ceiling);

    if let Some(targets) = fit {
        queue_hook_and_render(rep, g_idx, grp.has_hook, targets);
    } else if !fresh {
        queue_overflow_break_and_retry(rep, g_idx);
    }
}

/// Completes Pass A (`COLLECT_LINES`), resolving pagination (`PF` -> new page -> `PH` if overflowing)
/// and queueing `RunHook` + `RenderPrepared`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI pagination resolver for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_report_finish_collect(report_id: u32) {
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return;
        };
        let g_idx = rep.pending_group;
        let Some(grp) = rep.groups.get(g_idx).cloned() else {
            return;
        };
        if rep.collected_specs.is_empty() {
            if grp.has_hook {
                rep.queue.push_front(ReportPhase::RunHook {
                    group_idx: g_idx,
                    targets: Vec::new(),
                });
            }
            return;
        }

        let is_body = matches!(
            grp.kind,
            ReportGroupKind::ControlHeading(_)
                | ReportGroupKind::Detail
                | ReportGroupKind::ControlFooting(_)
        );

        if is_body && let Some(lim) = rep.page_limits {
            finish_collect_paged_body(rep, g_idx, &grp, lim);
            return;
        }

        if grp.kind == ReportGroupKind::ReportFooting
            && let Some(lim) = rep.page_limits
        {
            let fresh = rep.flags.has(ReportFlags::PENDING_FRESH_PAGE);
            let fit = resolve_targets_for_specs(
                &rep.collected_specs,
                rep.line_counter,
                None,
                Some(lim.heading()),
                fresh || rep.emitted_line_on_page == 0,
            )
            .filter(|t| t.last().copied().unwrap_or(0) <= lim.page_limit());
            if let Some(targets) = fit {
                queue_hook_and_render(rep, g_idx, grp.has_hook, targets);
            } else if !fresh && rep.emitted_line_on_page > 0 {
                rep.queue.push_front(ReportPhase::BeginGroup {
                    group_idx: g_idx,
                    on_fresh_page: true,
                });
                rep.queue.push_front(ReportPhase::StartFreshPage);
            }
            return;
        }

        queue_header_or_footer_group(rep, g_idx, &grp);
    });
}

/// Resolves and queues a `ReportHeading`, `PageHeading`, `PageFooting`, or unpaged `ReportFooting`.
///
/// # Arguments
///
/// * `rep` - Active [`ManagedReport`].
/// * `g_idx` - Group index being collected.
/// * `grp` - Group configuration.
pub(super) fn queue_header_or_footer_group(
    rep: &mut ManagedReport,
    g_idx: usize,
    grp: &RtGroupConfig,
) {
    let heading_floor = if matches!(
        grp.kind,
        ReportGroupKind::ReportHeading | ReportGroupKind::PageHeading
    ) {
        rep.page_limits.map(PageLimits::heading)
    } else {
        None
    };
    let start_lc = if grp.kind == ReportGroupKind::PageFooting {
        let base = if !rep.flags.has(ReportFlags::PF_PRESENTED_ON_PAGE)
            && let Some(lim) = rep.page_limits
        {
            rep.line_counter.max(lim.last_detail())
        } else {
            rep.line_counter
        };
        rep.flags.set_to(ReportFlags::PF_PRESENTED_ON_PAGE, true);
        base
    } else {
        rep.line_counter
    };
    if grp.kind == ReportGroupKind::PageHeading {
        rep.flags.set_to(ReportFlags::PH_PRESENTED_ON_PAGE, true);
    }
    if grp.kind == ReportGroupKind::ReportHeading
        && matches!(grp.next_group, RtNextGroup::NextPage)
        && rep.page_limits.is_some()
    {
        rep.queue.push_front(ReportPhase::StartFreshPage);
    }
    if let Some(targets) =
        resolve_targets_for_specs(&rep.collected_specs, start_lc, None, heading_floor, true)
    {
        queue_hook_and_render(rep, g_idx, grp.has_hook, targets);
    }
}

/// Pushes `[BeginGroup(PF..), StartFreshPage, BeginGroup(PH..), BeginGroup(g_idx, fresh=true)]` onto the front of `rep.queue`.
///
/// # Arguments
///
/// * `rep` - Active [`ManagedReport`].
/// * `g_idx` - Overflowing group index to retry on the next page.
pub(super) fn queue_overflow_break_and_retry(rep: &mut ManagedReport, g_idx: usize) {
    rep.queue.push_front(ReportPhase::BeginGroup {
        group_idx: g_idx,
        on_fresh_page: true,
    });
    let heading_groups = rep.find_all_groups(ReportGroupKind::PageHeading);
    for &ph_idx in heading_groups.iter().rev() {
        rep.queue.push_front(ReportPhase::BeginGroup {
            group_idx: ph_idx,
            on_fresh_page: true,
        });
    }
    rep.queue.push_front(ReportPhase::StartFreshPage);
    if rep.emitted_line_on_page > 0 {
        let footing_groups = rep.find_all_groups(ReportGroupKind::PageFooting);
        for &pf_idx in footing_groups.iter().rev() {
            rep.queue.push_front(ReportPhase::BeginGroup {
                group_idx: pf_idx,
                on_fresh_page: false,
            });
        }
    }
}

/// Pushes `RenderPrepared` (preceded by `RunHook` when `has_hook` is true) onto the front of `rep.queue`.
///
/// # Arguments
///
/// * `rep` - Active [`ManagedReport`].
/// * `group_idx` - Group index to render.
/// * `has_hook` - Whether a `USE BEFORE REPORTING` declarative exists for `group_idx`.
/// * `targets` - Resolved 1-based physical line targets.
pub(super) fn queue_hook_and_render(
    rep: &mut ManagedReport,
    group_idx: usize,
    has_hook: bool,
    targets: Vec<u32>,
) {
    rep.queue.push_front(ReportPhase::RenderPrepared {
        group_idx,
        targets: targets.clone(),
    });
    if has_hook {
        rep.queue
            .push_front(ReportPhase::RunHook { group_idx, targets });
    }
}

/// Resolves 1-based page line numbers for `specs` starting from `start_lc`.
///
/// # Arguments
///
/// * `specs` - Collected [`RtLineSpec`] sequence.
/// * `start_lc` - Starting `LINE-COUNTER` value.
/// * `first_detail_floor` - Optional `FIRST DETAIL` floor for body groups.
/// * `heading_floor` - Optional `HEADING` floor for header/report-footing groups.
/// * `is_fresh_page` - Whether resolution occurs at the top of a fresh page.
pub(super) fn resolve_targets_for_specs(
    specs: &[RtLineSpec],
    start_lc: u32,
    first_detail_floor: Option<u32>,
    heading_floor: Option<u32>,
    is_fresh_page: bool,
) -> Option<Vec<u32>> {
    let mut out = Vec::with_capacity(specs.len());
    let mut lc = start_lc;
    for (idx, &spec) in specs.iter().enumerate() {
        let target = match spec {
            RtLineSpec::Absolute(n) => {
                if n <= lc {
                    return None;
                }
                n
            }
            RtLineSpec::OnNextPage(n) => {
                if !is_fresh_page && idx == 0 {
                    return None;
                }
                let eff = first_detail_floor.map_or(n, |fd| n.max(fd));
                if eff <= lc {
                    return None;
                }
                eff
            }
            RtLineSpec::Relative(delta) => {
                if idx == 0 {
                    first_detail_floor.map_or_else(
                        || {
                            if let Some(hf) = heading_floor
                                && lc == 0
                            {
                                hf.saturating_add(delta.saturating_sub(1)).max(1)
                            } else {
                                lc.saturating_add(delta).max(1)
                            }
                        },
                        |fd| {
                            if lc < fd {
                                fd.max(lc.saturating_add(delta))
                            } else {
                                lc.saturating_add(delta)
                            }
                        },
                    )
                } else {
                    lc.saturating_add(delta)
                }
            }
        };
        lc = target;
        out.push(target);
    }
    Some(out)
}

/// Marks `suppress_current_group = true` when `SUPPRESS PRINTING` executes inside `DECLARATIVES`.
///
/// # Arguments
///
/// * `report_id` - Active report handle ID (`u32::MAX` suppresses all currently active reports).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 `SUPPRESS PRINTING`."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_report_suppress(report_id: u32) {
    with_report_table_mut(|tbl| {
        if report_id == u32::MAX {
            for rep in tbl.values_mut() {
                if rep.lifecycle == ReportLifecycleState::Active {
                    rep.flags.set_to(ReportFlags::SUPPRESS_CURRENT_GROUP, true);
                }
            }
        } else if let Some(rep) = tbl.get_mut(&report_id) {
            rep.flags.set_to(ReportFlags::SUPPRESS_CURRENT_GROUP, true);
        }
    });
}

/// Syncs `PAGE-COUNTER` and `PRINT-SWITCH` after a `USE BEFORE REPORTING` declarative finishes.
/// If suppressed, drops the queued `RenderPrepared` step for `pending_group`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `new_page_counter` - Updated `PAGE-COUNTER` read from COBOL storage.
/// * `print_switch` - Updated `PRINT-SWITCH` read from COBOL storage (`!= 0` suppresses group).
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI post-hook sync for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_report_after_hook(
    report_id: u32,
    new_page_counter: i32,
    print_switch: i32,
) {
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return;
        };
        if let Ok(pc) = u32::try_from(new_page_counter) {
            rep.page_counter = pc;
        }
        if print_switch != 0 {
            rep.flags.set_to(ReportFlags::SUPPRESS_CURRENT_GROUP, true);
        }
        if rep.flags.has(ReportFlags::SUPPRESS_CURRENT_GROUP)
            && matches!(rep.queue.front(), Some(ReportPhase::RenderPrepared { .. }))
        {
            let _ignored = rep.queue.pop_front();
        }
    });
}

/// Starts rendering the next resolved print line during `REPORT_STEP_RENDER_GROUP`,
/// returning the 1-based `target_line` (so MLIR updates `LINE-COUNTER` BEFORE evaluating `SOURCE` items!).
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI line starter for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_report_begin_render_line(report_id: u32) -> i32 {
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return 1;
        };
        let target = rep
            .render_targets
            .get(rep.render_line_cursor)
            .copied()
            .unwrap_or_else(|| rep.line_counter.saturating_add(1));
        rep.render_line_cursor = rep.render_line_cursor.saturating_add(1);
        rep.line_counter = target;
        rep.rendered_lines.push(ActiveRenderLine {
            target_line: target,
            buf: Vec::new(),
            right_col_1based: 0,
        });
        i32::try_from(target).unwrap_or(1)
    })
}

/// Places a formatted field slice onto the active print line during `REPORT_STEP_RENDER_GROUP`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `col_kind` - `0=None (omit), 1=Absolute, 2=Relative`.
/// * `col_val` - 1-based column or relative offset.
/// * `align_code` - `0=Left, 1=Center, 2=Right`.
/// * `group_indicate` - `1` if `GROUP INDICATE` applies to this field.
/// * `data_ptr` - Formatted ASCII/EBCDIC byte slice pointer.
/// * `data_len` - Byte length of `data_ptr`.
///
/// # Safety
///
/// `data_ptr` must be valid for `data_len` bytes when `data_len > 0`.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI column placer for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_put_item(
    report_id: u32,
    col_kind: u32,
    col_val: u32,
    align_code: u32,
    group_indicate: i32,
    data_ptr: *const u8,
    data_len: usize,
) {
    if col_kind == 0 {
        return;
    }
    // SAFETY: Caller passes valid formatted byte buffer.
    let raw = unsafe { slice_from_raw(data_ptr, data_len) };
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return;
        };
        let g_idx = rep.pending_group;
        let is_detail = rep
            .groups
            .get(g_idx)
            .is_some_and(|g| g.kind == ReportGroupKind::Detail);
        let indicate_ok = rep.group_indicate_ready.get(g_idx).copied().unwrap_or(true);
        let suppressed = is_detail && group_indicate != 0 && !indicate_ok;

        let Some(line) = rep.rendered_lines.last_mut() else {
            return;
        };

        let base_align = align_code & 0x3;
        let is_literal = (align_code & 0x4) != 0;
        let step_slot_cols = align_code >> 8;

        let (slice_to_write, start_col_1based) = compute_aligned_placement(
            raw,
            col_kind,
            col_val,
            base_align,
            is_literal,
            line.right_col_1based,
        );

        let w_u32 = u32::try_from(slice_to_write.len()).unwrap_or(0);
        let natural_right = if w_u32 == 0 {
            start_col_1based
        } else {
            start_col_1based.saturating_add(w_u32).saturating_sub(1)
        };
        line.right_col_1based = if step_slot_cols > 0 {
            natural_right.max(
                start_col_1based
                    .saturating_add(step_slot_cols)
                    .saturating_sub(1),
            )
        } else {
            natural_right
        };

        if suppressed || slice_to_write.is_empty() {
            return;
        }

        let start_idx = usize::try_from(start_col_1based.saturating_sub(1)).unwrap_or(0);
        let needed = start_idx.saturating_add(slice_to_write.len());
        if line.buf.len() < needed {
            line.buf.resize(needed, b' ');
        }
        for (dst, &b) in line
            .buf
            .iter_mut()
            .skip(start_idx)
            .zip(slice_to_write.iter())
        {
            *dst = b;
        }
    });
}

/// Computes `(trimmed_or_full_slice, 1_based_start_col)` for `LEFT`, `CENTER`, and `RIGHT` column alignment.
///
/// # Arguments
///
/// * `raw` - Formatted item bytes.
/// * `col_kind` - `1=Absolute, 2=Relative`.
/// * `col_val` - 1-based column or relative offset.
/// * `align_code` - `0=Default, 1=Center, 2=Right, 3=Left`.
/// * `is_literal` - Whether `raw` comes from a literal `VALUE` item.
/// * `prev_right_col` - Previous item's 1-based rightmost column on the line.
pub(super) fn compute_aligned_placement(
    raw: &[u8],
    col_kind: u32,
    col_val: u32,
    align_code: u32,
    is_literal: bool,
    prev_right_col: u32,
) -> (&[u8], u32) {
    let anchor = if col_kind == 2 {
        prev_right_col.saturating_add(col_val).max(1)
    } else {
        col_val.max(1)
    };
    match align_code {
        1 => {
            if is_literal {
                let half = u32::try_from(raw.len().saturating_sub(1) / 2).unwrap_or(0);
                (
                    trim_trailing_ascii_spaces(raw),
                    anchor.saturating_sub(half).max(1),
                )
            } else {
                let trimmed = trim_ascii_spaces(raw);
                let half_usize = if trimmed.len() == raw.len() {
                    trimmed.len().saturating_sub(1) / 2
                } else {
                    trimmed.len() / 2
                };
                let half = u32::try_from(half_usize).unwrap_or(0);
                (trimmed, anchor.saturating_sub(half).max(1))
            }
        }
        2 => {
            let trimmed = trim_trailing_ascii_spaces(raw);
            let len_u32 = u32::try_from(trimmed.len()).unwrap_or(1).max(1);
            (
                trimmed,
                anchor.saturating_add(1).saturating_sub(len_u32).max(1),
            )
        }
        3 => {
            let first = raw.iter().position(|&b| b != b' ').unwrap_or(raw.len());
            (raw.get(first..).unwrap_or(&[]), anchor)
        }
        _ => (raw, anchor),
    }
}

/// Trims leading and trailing ASCII spaces (`0x20`).
///
/// # Arguments
///
/// * `bytes` - Input byte slice.
pub(super) fn trim_ascii_spaces(bytes: &[u8]) -> &[u8] {
    let first = bytes.iter().position(|&b| b != b' ').unwrap_or(bytes.len());
    let tail = bytes.get(first..).unwrap_or(&[]);
    trim_trailing_ascii_spaces(tail)
}

/// Trims trailing ASCII spaces (`0x20`).
///
/// # Arguments
///
/// * `bytes` - Input byte slice.
pub(super) fn trim_trailing_ascii_spaces(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().rposition(|&b| b != b' ').map_or(0, |p| p + 1);
    bytes.get(..end).unwrap_or(&[])
}

/// Inspects `rep.queue` after a `ControlFooting` renders and returns `(suppress_all, suppress_next_page)`:
/// - `suppress_all`: true during `TERMINATE` (`FinishTerminate` queued), per ISO Report Writer rules.
/// - `suppress_next_page`: true when any enclosing `ControlFooting` remains in the current break.
///
/// # Arguments
///
/// * `rep` - Active [`ManagedReport`].
pub(super) fn classify_cf_next_group_suppression(rep: &ManagedReport) -> (bool, bool) {
    if rep
        .queue
        .iter()
        .any(|p| matches!(p, ReportPhase::FinishTerminate))
    {
        return (true, true);
    }
    for phase in &rep.queue {
        match phase {
            ReportPhase::BeginGroup { .. } => return (false, true),
            ReportPhase::UseCurrentControls => break,
            _ => {}
        }
    }
    (false, false)
}

/// Applies `NEXT GROUP` advancement to `rep` after a body or `ReportHeading` group renders.
///
/// # Arguments
///
/// * `rep` - Active [`ManagedReport`].
/// * `grp` - Rendered group configuration.
/// * `is_body` - Whether `grp` is `CH`, `DE`, or `CF`.
/// * `eff_next_group` - Effective [`RtNextGroup`] after `CF` suppression rules.
pub(super) fn apply_post_render_next_group(
    rep: &mut ManagedReport,
    grp: &RtGroupConfig,
    is_body: bool,
    eff_next_group: RtNextGroup,
) {
    if is_body {
        if let Some(lim) = rep.page_limits {
            match eff_next_group {
                RtNextGroup::None => {}
                RtNextGroup::NextPage => rep.flags.set_to(ReportFlags::DEFERRED_NEXT_PAGE, true),
                RtNextGroup::Absolute(n) => {
                    if n > rep.line_counter && n <= lim.footing() {
                        rep.line_counter = n;
                    } else {
                        rep.flags.set_to(ReportFlags::DEFERRED_NEXT_PAGE, true);
                    }
                }
                RtNextGroup::Relative(d) => {
                    let cand = rep.line_counter.saturating_add(d);
                    if cand <= lim.footing() {
                        rep.line_counter = cand;
                    } else {
                        rep.flags.set_to(ReportFlags::DEFERRED_NEXT_PAGE, true);
                    }
                }
            }
        } else {
            match eff_next_group {
                RtNextGroup::Absolute(n) if n > rep.line_counter => rep.line_counter = n,
                RtNextGroup::Relative(d) => {
                    rep.line_counter = rep.line_counter.saturating_add(d);
                }
                RtNextGroup::None | RtNextGroup::NextPage | RtNextGroup::Absolute(_) => {}
            }
        }
    } else if grp.kind == ReportGroupKind::ReportHeading {
        match grp.next_group {
            RtNextGroup::Absolute(n) if n > rep.line_counter => rep.line_counter = n,
            RtNextGroup::Relative(d) => rep.line_counter = rep.line_counter.saturating_add(d),
            _ => {}
        }
    }
}

/// Flushes all rendered lines of `pending_group` to the open `FD`, updates `GROUP INDICATE`,
/// and applies `NEXT GROUP`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI group committer for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_report_finish_render_group(report_id: u32) {
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return;
        };
        let g_idx = rep.pending_group;
        let Some(grp) = rep.groups.get(g_idx).cloned() else {
            return;
        };
        let lines = std::mem::take(&mut rep.rendered_lines);
        let had_lines = !lines.is_empty();
        rep.flush_lines_to_fd(&lines);

        if grp.kind == ReportGroupKind::Detail {
            for flag in rep.group_indicate_ready.iter_mut().skip(g_idx).take(1) {
                *flag = false;
            }
            if had_lines {
                rep.flags.set_to(ReportFlags::AFTER_NEW_PAGE, false);
            }
        }

        let is_body = matches!(
            grp.kind,
            ReportGroupKind::ControlHeading(_)
                | ReportGroupKind::Detail
                | ReportGroupKind::ControlFooting(_)
        );
        if is_body && had_lines {
            rep.flags.set_to(ReportFlags::BODY_EMITTED_ON_PAGE, true);
        }
        let (suppress_all, suppress_np) = if matches!(grp.kind, ReportGroupKind::ControlFooting(_))
        {
            classify_cf_next_group_suppression(rep)
        } else {
            (false, false)
        };
        let eff_next_group =
            if suppress_all || (suppress_np && matches!(grp.next_group, RtNextGroup::NextPage)) {
                RtNextGroup::None
            } else {
                grp.next_group
            };
        apply_post_render_next_group(rep, &grp, is_body, eff_next_group);
    });
}

/// Adds a decimal addend `(unscaled_hi, unscaled_lo, scale)` to `SUM` counter `sum_idx` when
/// `UPON` detail filtering matches the active `GENERATE` target (`detail_group_idx`).
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `sum_idx` - Zero-based `SUM` counter index.
/// * `detail_group_idx` - Active `DETAIL` group index (`-1` for summary `GENERATE`).
/// * `val_str_ptr` - Decimal string representation pointer (e.g. from `m20_dec` or formatted numeric).
/// * `val_str_len` - Byte length of `val_str_ptr`.
///
/// # Safety
///
/// `val_str_ptr` must be valid for `val_str_len` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI `SUM` accumulator for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_add_sum_ascii(
    report_id: u32,
    sum_idx: u32,
    detail_group_idx: i32,
    val_str_ptr: *const u8,
    val_str_len: usize,
) {
    // SAFETY: Caller passes valid numeric string bytes.
    let raw = unsafe { lossy_string_from_raw(val_str_ptr, val_str_len) };
    let Some(addend) = parse_decimal_bytes(raw.trim()) else {
        return;
    };
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return;
        };
        let s_idx = usize::try_from(sum_idx).unwrap_or(0);
        let allowed = if let Some(sc) = rep.sum_configs.get(s_idx) {
            if sc.upon_details.is_empty() {
                true
            } else if let Ok(d_idx) = usize::try_from(detail_group_idx)
                && let Some(dg) = rep.groups.get(d_idx)
            {
                sc.upon_details
                    .iter()
                    .any(|u| u.eq_ignore_ascii_case(&dg.name))
            } else {
                false
            }
        } else {
            false
        };
        if allowed {
            for acc in rep.sum_values.iter_mut().skip(s_idx).take(1) {
                *acc = acc.checked_add(&addend).map_or(*acc, |(next, _)| next);
            }
        }
    });
}

/// Parses a signed decimal string (`"123.45"`, `"-007"`, `"+12"`) into a [`FixedDecimal`].
///
/// # Arguments
///
/// * `s` - Trimmed ASCII numeric text.
pub(super) fn parse_decimal_bytes(s: &str) -> Option<FixedDecimal> {
    if s.is_empty() {
        return Some(FixedDecimal::ZERO);
    }
    let (neg, rest) = s.strip_prefix('-').map_or_else(
        || {
            s.strip_prefix('+')
                .map_or((false, s), |r| (false, r.trim()))
        },
        |r| (true, r.trim()),
    );
    let (rest, trailing_neg) = rest.strip_suffix('-').map_or_else(
        || {
            rest.strip_suffix('+')
                .map_or((rest, false), |r| (r.trim(), false))
        },
        |r| (r.trim(), true),
    );
    let is_neg = neg || trailing_neg;
    let mut cleaned = String::with_capacity(rest.len() + 1);
    if is_neg {
        cleaned.push('-');
    }
    let mut saw_digit = false;
    for ch in rest.chars() {
        if ch.is_ascii_digit() {
            saw_digit = true;
            cleaned.push(ch);
        } else if ch == '.' {
            cleaned.push('.');
        }
    }
    if !saw_digit {
        return Some(FixedDecimal::ZERO);
    }
    FixedDecimal::parse_str(&cleaned).ok()
}
