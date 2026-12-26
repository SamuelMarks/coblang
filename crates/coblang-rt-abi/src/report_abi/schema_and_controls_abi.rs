//! Cohesive `schema_and_controls_abi` submodule for `report_abi`.

use super::{
    ActiveRenderLine, ManagedReport, REPORT_STEP_ACCUM_SUMS, REPORT_STEP_CHECK_GATE,
    REPORT_STEP_DONE, REPORT_STEP_RENDER_GROUP, REPORT_STEP_RUN_HOOK, REPORT_TABLE, ReportFlags,
    ReportPhase, RtControlSlot, RtGroupConfig, RtNextGroup, RtSumConfig,
};
use crate::fileio_abi::{implicit_close_open_files_with_warning, write_report_line_to_open_file};
use coblang_decimal::FixedDecimal;
use coblang_report::{PageLimits, ReportGroupKind, ReportLifecycleState};
use std::collections::{BTreeMap, VecDeque};
use std::io::Write as _;

impl ReportFlags {
    /// Whether at least one `GENERATE` has occurred since `INITIATE`.
    pub(super) const HAS_GENERATED: u16 = 1 << 0;
    /// Whether any line has ever been written since `INITIATE`.
    pub(super) const ANY_LINE_EMITTED: u16 = 1 << 1;
    /// Whether any body group (`CH`/`DE`/`CF`) has emitted a line on the current page.
    pub(super) const BODY_EMITTED_ON_PAGE: u16 = 1 << 2;
    /// Whether `PAGE HEADING` has been presented on the current page.
    pub(super) const PH_PRESENTED_ON_PAGE: u16 = 1 << 3;
    /// Whether `PAGE FOOTING` has started presenting on the current page.
    pub(super) const PF_PRESENTED_ON_PAGE: u16 = 1 << 4;
    /// Deferred `NEXT GROUP NEXT PAGE` flag.
    pub(super) const DEFERRED_NEXT_PAGE: u16 = 1 << 5;
    /// Suppress trailing page pad in `FinishTerminate` when `RF` followed `PF` on a fresh page.
    pub(super) const SKIP_FINAL_PAD: u16 = 1 << 6;
    /// Suppress flag set by `SUPPRESS PRINTING` or `PRINT-SWITCH != 0`.
    pub(super) const SUPPRESS_CURRENT_GROUP: u16 = 1 << 7;
    /// `true` when at the top of a fresh page for `PRESENT AFTER NEW PAGE`.
    pub(super) const AFTER_NEW_PAGE: u16 = 1 << 8;
    /// Whether `pending_group` is already retrying on a fresh page.
    pub(super) const PENDING_FRESH_PAGE: u16 = 1 << 9;

    /// Returns `true` when `bit` is set.
    ///
    /// # Arguments
    ///
    /// * `bit` - Single-bit flag mask to query.
    pub(super) const fn has(self, bit: u16) -> bool {
        (self.0 & bit) != 0
    }

    /// Sets or clears `bit` according to `enabled`.
    ///
    /// # Arguments
    ///
    /// * `bit` - Single-bit flag mask to update.
    /// * `enabled` - New boolean value for `bit`.
    pub(super) const fn set_to(&mut self, bit: u16, enabled: bool) {
        if enabled {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }
}

impl ManagedReport {
    /// Creates an inactive, unconfigured [`ManagedReport`].
    pub(super) const fn new() -> Self {
        Self {
            report_name: String::new(),
            file_name: String::new(),
            assign_label: String::new(),
            page_limits: None,
            active_col_limit: 0,
            active_code_prefix: Vec::new(),
            lifecycle: ReportLifecycleState::Inactive,
            page_counter: 0,
            line_counter: 0,
            emitted_line_on_page: 0,
            flags: ReportFlags(ReportFlags::AFTER_NEW_PAGE),
            controls: Vec::new(),
            sum_configs: Vec::new(),
            sum_values: Vec::new(),
            groups: Vec::new(),
            group_indicate_ready: Vec::new(),
            after_new_controls: Vec::new(),
            queue: VecDeque::new(),
            pending_group: 0,
            collected_specs: Vec::new(),
            render_targets: Vec::new(),
            render_line_cursor: 0,
            rendered_lines: Vec::new(),
        }
    }

    /// Finds all group indices matching `kind` in declaration order (for `RH`, `PH`, `PF`, `RF`).
    ///
    /// # Arguments
    ///
    /// * `kind` - Target [`ReportGroupKind`] to match.
    pub(super) fn find_all_groups(&self, kind: ReportGroupKind) -> Vec<usize> {
        self.groups
            .iter()
            .enumerate()
            .filter_map(|(i, g)| (g.kind == kind).then_some(i))
            .collect()
    }

    /// Writes a slice of `(target_line, content)` lines to the open `FD` file connector.
    ///
    /// # Arguments
    ///
    /// * `lines` - Prepared physical lines to flush.
    pub(super) fn flush_lines_to_fd(&mut self, lines: &[ActiveRenderLine]) {
        for rl in lines {
            let mut content = rl.buf.clone();
            if self.active_col_limit > 0 && content.len() > self.active_col_limit {
                content.truncate(self.active_col_limit);
            }
            if !self.flags.has(ReportFlags::ANY_LINE_EMITTED) {
                let skip = rl.target_line.saturating_sub(1);
                for _ in 0..skip {
                    write_report_line_to_open_file(&self.file_name, &self.active_code_prefix, 2, 1);
                }
                let mut full = self.active_code_prefix.clone();
                full.extend_from_slice(&content);
                write_report_line_to_open_file(&self.file_name, &full, 2, 1);
                self.flags.set_to(ReportFlags::ANY_LINE_EMITTED, true);
            } else if self.emitted_line_on_page == 0 {
                // First line on a subsequent page: advance past remaining lines of prior page if paged.
                let skip = rl.target_line.saturating_sub(1);
                for _ in 0..skip {
                    write_report_line_to_open_file(&self.file_name, &self.active_code_prefix, 2, 1);
                }
                let mut full = self.active_code_prefix.clone();
                full.extend_from_slice(&content);
                write_report_line_to_open_file(&self.file_name, &full, 2, 1);
            } else {
                let down = rl.target_line.saturating_sub(self.emitted_line_on_page);
                let blank_between = down.saturating_sub(1);
                for _ in 0..blank_between {
                    write_report_line_to_open_file(&self.file_name, &self.active_code_prefix, 2, 1);
                }
                let mut full = self.active_code_prefix.clone();
                full.extend_from_slice(&content);
                write_report_line_to_open_file(&self.file_name, &full, 2, i64::from(down != 0));
            }
            self.emitted_line_on_page = rl.target_line;
            self.line_counter = rl.target_line;
        }
    }

    /// Pads remaining blank lines down to `page_limit` before advancing to a new page (or at report end).
    pub(super) fn pad_page_to_limit(&mut self) {
        if let Some(lim) = self.page_limits
            && self.emitted_line_on_page > 0
            && self.emitted_line_on_page < lim.page_limit()
        {
            let rem = lim.page_limit() - self.emitted_line_on_page;
            for _ in 0..rem {
                write_report_line_to_open_file(&self.file_name, &self.active_code_prefix, 2, 1);
            }
            self.emitted_line_on_page = lim.page_limit();
        }
    }
}

/// Executes `f` with shared access to [`REPORT_TABLE`].
///
/// # Arguments
///
/// * `f` - Closure reading [`REPORT_TABLE`].
pub(super) fn with_report_table<R>(f: impl FnOnce(&BTreeMap<u32, ManagedReport>) -> R) -> R {
    let guard = REPORT_TABLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&guard)
}

/// Executes `f` with exclusive access to [`REPORT_TABLE`].
///
/// # Arguments
///
/// * `f` - Closure mutating [`REPORT_TABLE`].
pub(super) fn with_report_table_mut<R>(
    f: impl FnOnce(&mut BTreeMap<u32, ManagedReport>) -> R,
) -> R {
    let mut guard = REPORT_TABLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

/// Resets all report instances (called on run-unit teardown / tests).
pub fn reset_report_runtime_state() {
    with_report_table_mut(BTreeMap::clear);
}

/// Decodes a raw `(ptr, len)` UTF-8 byte slice safely.
///
/// # Arguments
///
/// * `ptr` - Raw byte pointer (`null` allowed when `len == 0`).
/// * `len` - Byte length of `ptr`.
///
/// # Safety
///
/// `ptr` must be valid for `len` bytes when `len > 0`.
#[expect(
    unsafe_code,
    reason = "Delegates report C-ABI pointer-slice decoding to `AbiReadSlice`."
)]
pub(super) unsafe fn slice_from_raw<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    // SAFETY: Caller guarantees non-null `ptr` spans `len` readable bytes.
    unsafe { crate::field_abi::AbiReadSlice::from_raw(ptr, len, "coblang_rt_report", "ptr") }
        .map_or(&[], crate::field_abi::AbiReadSlice::as_slice)
}

/// Decodes a raw `(ptr, len)` slice into an owned UTF-8 [`String`].
///
/// # Arguments
///
/// * `ptr` - Raw byte pointer (`null` allowed when `len == 0`).
/// * `len` - Byte length of `ptr`.
///
/// # Safety
///
/// `ptr` must be valid for `len` bytes when `len > 0`.
#[expect(
    unsafe_code,
    reason = "Internal UTF-8 string helper wrapping `slice_from_raw`."
)]
pub(super) unsafe fn lossy_string_from_raw(ptr: *const u8, len: usize) -> String {
    // SAFETY: Caller guarantees `[ptr..ptr + len)` is readable.
    let raw = unsafe { slice_from_raw(ptr, len) };
    String::from_utf8_lossy(raw).into_owned()
}

/// Initializes static schema metadata for `report_id` prior to `coblang_rt_report_initiate`.
///
/// # Arguments
///
/// * `report_id` - Zero-based report handle ID.
/// * `report_name_ptr` - Original report name UTF-8 pointer.
/// * `report_name_len` - Byte length of `report_name_ptr`.
/// * `file_name_ptr` - Associated `FD` file name UTF-8 pointer.
/// * `file_name_len` - Byte length of `file_name_ptr`.
/// * `assign_ptr` - Associated `ASSIGN` target label UTF-8 pointer.
/// * `assign_len` - Byte length of `assign_ptr`.
/// * `page_limit` - `PAGE LIMIT` (`<= 0` when unpaged).
/// * `heading` - `HEADING` line (`<= 0` when omitted).
/// * `first_detail` - `FIRST DETAIL` line (`<= 0` when omitted).
/// * `last_detail` - `LAST DETAIL` line (`<= 0` when omitted).
/// * `footing` - `FOOTING` line (`<= 0` when omitted).
/// * `control_count` - Number of control levels.
/// * `sum_count` - Number of `SUM` counters.
/// * `group_count` - Number of typed report groups.
///
/// # Safety
///
/// String pointers must be valid for their corresponding byte lengths.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_init_schema(
    report_id: u32,
    report_name_ptr: *const u8,
    report_name_len: usize,
    file_name_ptr: *const u8,
    file_name_len: usize,
    assign_ptr: *const u8,
    assign_len: usize,
    page_limit: i64,
    heading: i64,
    first_detail: i64,
    last_detail: i64,
    footing: i64,
    control_count: u32,
    sum_count: u32,
    group_count: u32,
) {
    // SAFETY: Caller passes valid static string slices from compiled MLIR constants.
    let rep_name = unsafe { lossy_string_from_raw(report_name_ptr, report_name_len) };
    // SAFETY: Caller passes valid static string slices from compiled MLIR constants.
    let f_name = unsafe { lossy_string_from_raw(file_name_ptr, file_name_len) };
    // SAFETY: Caller passes valid static string slices from compiled MLIR constants.
    let a_lbl = unsafe { lossy_string_from_raw(assign_ptr, assign_len) };

    with_report_table_mut(|tbl| {
        let rep = tbl.entry(report_id).or_insert_with(ManagedReport::new);
        if rep.lifecycle == ReportLifecycleState::Active {
            return;
        }
        rep.report_name = rep_name;
        rep.file_name = f_name;
        rep.assign_label = a_lbl;
        rep.page_limits = if page_limit > 0 {
            let pl = u32::try_from(page_limit).unwrap_or(66);
            let h = u32::try_from(heading).ok().filter(|&v| v > 0);
            let fd = u32::try_from(first_detail).ok().filter(|&v| v > 0);
            let ld = u32::try_from(last_detail).ok().filter(|&v| v > 0);
            let ft = u32::try_from(footing).ok().filter(|&v| v > 0);
            PageLimits::try_new(pl, h, fd, ld, ft).ok()
        } else {
            None
        };
        let c_cnt = usize::try_from(control_count).unwrap_or(0);
        let s_cnt = usize::try_from(sum_count).unwrap_or(0);
        let g_cnt = usize::try_from(group_count).unwrap_or(0);
        rep.controls = (0..c_cnt)
            .map(|_| RtControlSlot {
                prior_bytes: Vec::new(),
                current_bytes: Vec::new(),
                live_addr: 0,
                live_len: 0,
            })
            .collect();
        rep.after_new_controls = vec![false; c_cnt];
        rep.sum_configs = (0..s_cnt)
            .map(|_| RtSumConfig {
                owner_ctrl: 0,
                reset_ctrl: 0,
                rolling_from: Vec::new(),
                upon_details: Vec::new(),
            })
            .collect();
        rep.sum_values = vec![FixedDecimal::ZERO; s_cnt];
        rep.groups = (0..g_cnt)
            .map(|_| RtGroupConfig {
                name: String::new(),
                kind: ReportGroupKind::Detail,
                next_group: RtNextGroup::None,
                has_hook: false,
            })
            .collect();
        rep.group_indicate_ready = vec![true; g_cnt];
    });
}

/// Configures static metadata for a single report group `group_idx` on `report_id`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `group_idx` - Zero-based group index.
/// * `name_ptr` - Group name UTF-8 pointer.
/// * `name_len` - Group name byte length.
/// * `role_code` - `0=RH, 1=PH, 2=CH, 3=DE, 4=CF, 5=PF, 6=RF`.
/// * `ctrl_idx` - Control index for `CH`/`CF`.
/// * `ng_kind` - `0=None, 1=Absolute, 2=Relative, 3=NextPage`.
/// * `ng_val` - Line/offset value for `NEXT GROUP`.
/// * `has_hook` - `1` if a `USE BEFORE REPORTING` declarative is bound to this group.
///
/// # Safety
///
/// `name_ptr` must be valid for `name_len` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_config_group(
    report_id: u32,
    group_idx: u32,
    name_ptr: *const u8,
    name_len: usize,
    role_code: u32,
    ctrl_idx: u32,
    ng_kind: u32,
    ng_val: u32,
    has_hook: i32,
) {
    // SAFETY: Caller passes valid static string bytes.
    let g_name = unsafe { lossy_string_from_raw(name_ptr, name_len) };
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return;
        };
        if rep.lifecycle == ReportLifecycleState::Active {
            return;
        }
        let g_idx = usize::try_from(group_idx).unwrap_or(0);
        let Some(slot) = rep.groups.get_mut(g_idx) else {
            return;
        };
        let ci = coblang_report::ControlLevelIndex::new(u16::try_from(ctrl_idx).unwrap_or(0));
        slot.name = g_name;
        slot.kind = match role_code {
            0 => ReportGroupKind::ReportHeading,
            1 => ReportGroupKind::PageHeading,
            2 => ReportGroupKind::ControlHeading(ci),
            4 => ReportGroupKind::ControlFooting(ci),
            5 => ReportGroupKind::PageFooting,
            6 => ReportGroupKind::ReportFooting,
            _ => ReportGroupKind::Detail,
        };
        slot.next_group = match ng_kind {
            1 => RtNextGroup::Absolute(ng_val),
            2 => RtNextGroup::Relative(ng_val),
            3 => RtNextGroup::NextPage,
            _ => RtNextGroup::None,
        };
        slot.has_hook = has_hook != 0;
    });
}

/// Configures a `SUM` counter's control ownership, `RESET ON` level, rolling inputs, and `UPON` filters.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `sum_idx` - Zero-based `SUM` counter index.
/// * `owner_ctrl` - Owning `CONTROL FOOTING` level index.
/// * `reset_ctrl` - `RESET ON` control level index.
///
/// # Safety
///
/// Pure integer configuration; always safe to call.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_report_config_sum(
    report_id: u32,
    sum_idx: u32,
    owner_ctrl: u32,
    reset_ctrl: u32,
) {
    with_report_table_mut(|tbl| {
        let idx = usize::try_from(sum_idx).unwrap_or(0);
        if let Some(rep) = tbl.get_mut(&report_id)
            && rep.lifecycle == ReportLifecycleState::Inactive
            && let Some(sc) = rep.sum_configs.get_mut(idx)
        {
            sc.owner_ctrl = usize::try_from(owner_ctrl).unwrap_or(0);
            sc.reset_ctrl = usize::try_from(reset_ctrl).unwrap_or(0);
        }
    });
}

/// Registers a rolling `sub_sum_idx -> sum_idx` link or `UPON detail_name` filter on `sum_idx`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `sum_idx` - Target `SUM` counter index.
/// * `sub_sum_idx` - Subordinate `SUM` counter index (`< 0` when registering `upon_ptr`).
/// * `upon_ptr` - Optional uppercase `UPON` detail group name UTF-8 pointer.
/// * `upon_len` - Byte length of `upon_ptr`.
///
/// # Safety
///
/// `upon_ptr` must be valid for `upon_len` bytes when `upon_len > 0`.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_config_sum_link(
    report_id: u32,
    sum_idx: u32,
    sub_sum_idx: i32,
    upon_ptr: *const u8,
    upon_len: usize,
) {
    // SAFETY: Caller passes valid static string bytes when `upon_len > 0`.
    let upon_s = unsafe { lossy_string_from_raw(upon_ptr, upon_len) };
    with_report_table_mut(|tbl| {
        let idx = usize::try_from(sum_idx).unwrap_or(0);
        if let Some(rep) = tbl.get_mut(&report_id)
            && rep.lifecycle == ReportLifecycleState::Inactive
            && let Some(sc) = rep.sum_configs.get_mut(idx)
        {
            if let Ok(sub_u) = usize::try_from(sub_sum_idx) {
                sc.rolling_from.push(sub_u);
            }
            if !upon_s.is_empty() {
                sc.upon_details.push(upon_s);
            }
        }
    });
}

/// Executes `INITIATE` on `report_id`, returning `0` on fresh activation or `1` if already active.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `site_ptr` - Source `<file>:<line>` UTF-8 pointer.
/// * `site_len` - Byte length of `site_ptr`.
///
/// # Safety
///
/// `site_ptr` must be valid for `site_len` bytes.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_initiate(
    report_id: u32,
    site_ptr: *const u8,
    site_len: usize,
) -> i32 {
    // SAFETY: Caller passes valid static site bytes.
    let site = unsafe { lossy_string_from_raw(site_ptr, site_len) };
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return 1;
        };
        if rep.lifecycle == ReportLifecycleState::Active {
            let _ignored = writeln!(
                crate::cob_lifecycle_abi::HostStderrWriter,
                "libcob: {site}: error: INITIATE {} was already done",
                rep.report_name
            );
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
            return 1;
        }
        rep.lifecycle = ReportLifecycleState::Active;
        rep.page_counter = 1;
        rep.line_counter = 0;
        rep.emitted_line_on_page = 0;
        rep.flags = ReportFlags(ReportFlags::AFTER_NEW_PAGE);
        rep.after_new_controls.fill(false);
        rep.sum_values.fill(FixedDecimal::ZERO);
        rep.group_indicate_ready.fill(true);
        rep.queue.clear();
        0
    })
}

/// Updates dynamic `CODE IS` prefix and `COLUMNS` limit on `report_id` prior to `GENERATE`/`TERMINATE`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `code_ptr` - `CODE` prefix byte pointer (`null` when no `CODE` clause).
/// * `code_len` - Byte length of `code_ptr`.
/// * `col_limit` - Horizontal column limit (`<= 0` when unbounded).
///
/// # Safety
///
/// `code_ptr` must be valid for `code_len` bytes when `code_len > 0`.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_set_dynamic_env(
    report_id: u32,
    code_ptr: *const u8,
    code_len: usize,
    col_limit: i64,
) {
    // SAFETY: Caller passes valid live buffer or literal pointer.
    let code = unsafe { slice_from_raw(code_ptr, code_len) }.to_vec();
    with_report_table_mut(|tbl| {
        if let Some(rep) = tbl.get_mut(&report_id) {
            rep.active_code_prefix = code;
            rep.active_col_limit = usize::try_from(col_limit).unwrap_or(0);
        }
    });
}

/// Snapshots a live control variable (`ctrl_idx`) before `GENERATE` / `TERMINATE`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `ctrl_idx` - Zero-based control index.
/// * `live_ptr` - Live COBOL memory address of the control variable (`null` for `FINAL`).
/// * `live_len` - Byte length of the control variable (`0` for `FINAL`).
///
/// # Safety
///
/// `live_ptr` must be valid for read/write of `live_len` bytes during the statement when non-null.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_snapshot_control(
    report_id: u32,
    ctrl_idx: u32,
    live_ptr: *mut u8,
    live_len: usize,
) {
    // SAFETY: Caller passes live COBOL storage slice for control variable.
    let cur = unsafe { slice_from_raw(live_ptr.cast_const(), live_len) }.to_vec();
    with_report_table_mut(|tbl| {
        let idx = usize::try_from(ctrl_idx).unwrap_or(0);
        if let Some(rep) = tbl.get_mut(&report_id)
            && let Some(slot) = rep.controls.get_mut(idx)
        {
            slot.current_bytes = cur;
            slot.live_addr = live_ptr.addr();
            slot.live_len = live_len;
        }
    });
}

/// Queues initial `RH` + `CH` groups or control-break `CF` -> `RollAndResetSums` -> `CH` phases on `rep`.
///
/// # Arguments
///
/// * `rep` - Active [`ManagedReport`] being prepared for `GENERATE`.
pub(super) fn queue_generate_control_breaks(rep: &mut ManagedReport) {
    if !rep.flags.has(ReportFlags::HAS_GENERATED) {
        rep.flags.set_to(ReportFlags::HAS_GENERATED, true);
        for c in &mut rep.controls {
            c.prior_bytes.clone_from(&c.current_bytes);
        }
        rep.after_new_controls.fill(true);
        for rh_idx in rep.find_all_groups(ReportGroupKind::ReportHeading) {
            rep.queue.push_back(ReportPhase::BeginGroup {
                group_idx: rh_idx,
                on_fresh_page: false,
            });
        }
        for lvl in 0..rep.controls.len() {
            let ci = coblang_report::ControlLevelIndex::new(u16::try_from(lvl).unwrap_or(0));
            for (g_idx, g) in rep.groups.iter().enumerate() {
                if g.kind == ReportGroupKind::ControlHeading(ci) {
                    rep.queue.push_back(ReportPhase::BeginGroup {
                        group_idx: g_idx,
                        on_fresh_page: false,
                    });
                }
            }
        }
    } else if let Some(break_lvl) = rep
        .controls
        .iter()
        .position(|c| c.live_len > 0 && c.prior_bytes != c.current_bytes)
    {
        rep.queue.push_back(ReportPhase::UsePriorControls);
        for lvl in (break_lvl..rep.controls.len()).rev() {
            let ci = coblang_report::ControlLevelIndex::new(u16::try_from(lvl).unwrap_or(0));
            for (g_idx, g) in rep.groups.iter().enumerate() {
                if g.kind == ReportGroupKind::ControlFooting(ci) {
                    rep.queue.push_back(ReportPhase::BeginGroup {
                        group_idx: g_idx,
                        on_fresh_page: false,
                    });
                }
            }
            rep.queue.push_back(ReportPhase::RollAndResetSums(lvl));
        }
        rep.queue.push_back(ReportPhase::UseCurrentControls);
        for flag in rep.after_new_controls.iter_mut().skip(break_lvl) {
            *flag = true;
        }
        for lvl in break_lvl..rep.controls.len() {
            let ci = coblang_report::ControlLevelIndex::new(u16::try_from(lvl).unwrap_or(0));
            for (g_idx, g) in rep.groups.iter().enumerate() {
                if g.kind == ReportGroupKind::ControlHeading(ci) {
                    rep.queue.push_back(ReportPhase::BeginGroup {
                        group_idx: g_idx,
                        on_fresh_page: false,
                    });
                }
            }
        }
    }
}

/// Begins a `GENERATE` statement (`detail_group_idx >= 0` for detail, `-1` for summary `GENERATE report`).
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `report_name_ptr` - Report name UTF-8 pointer (used if report was never initialized).
/// * `report_name_len` - Report name byte length.
/// * `detail_group_idx` - Target `DETAIL` group index (`-1` for summary `GENERATE`).
/// * `site_ptr` - `<file>:<line>` UTF-8 pointer.
/// * `site_len` - `<file>:<line>` byte length.
///
/// # Safety
///
/// String pointers must be valid for their corresponding lengths.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_begin_generate(
    report_id: u32,
    report_name_ptr: *const u8,
    report_name_len: usize,
    detail_group_idx: i32,
    site_ptr: *const u8,
    site_len: usize,
) -> i32 {
    // SAFETY: Caller passes valid static string slices.
    let fallback_name = unsafe { lossy_string_from_raw(report_name_ptr, report_name_len) };
    // SAFETY: Caller passes valid static string slices.
    let site = unsafe { lossy_string_from_raw(site_ptr, site_len) };

    let inactive_name = with_report_table_mut(|tbl| match tbl.get_mut(&report_id) {
        Some(rep) if rep.lifecycle == ReportLifecycleState::Active => {
            rep.queue.clear();
            rep.after_new_controls.fill(false);
            queue_generate_control_breaks(rep);
            rep.queue
                .push_back(ReportPhase::AccumulateSums(detail_group_idx));
            if let Ok(d_idx) = usize::try_from(detail_group_idx) {
                rep.queue.push_back(ReportPhase::BeginGroup {
                    group_idx: d_idx,
                    on_fresh_page: false,
                });
            }
            None
        }
        Some(rep) if !rep.report_name.is_empty() => Some(rep.report_name.clone()),
        _ => Some(fallback_name),
    });

    if let Some(rname) = inactive_name {
        let _ignored = writeln!(
            crate::cob_lifecycle_abi::HostStderrWriter,
            "libcob: {site}: error: GENERATE {rname} but no INITIATE was done"
        );
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
        if implicit_close_open_files_with_warning(&site) {
            crate::exit_process_flushing_coverage(1);
        }
        return 1;
    }
    0
}

/// Begins a `TERMINATE` statement on `report_id`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `report_name_ptr` - Report name UTF-8 pointer.
/// * `report_name_len` - Report name byte length.
/// * `site_ptr` - `<file>:<line>` UTF-8 pointer.
/// * `site_len` - `<file>:<line>` byte length.
///
/// # Safety
///
/// String pointers must be valid for their corresponding lengths.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_begin_terminate(
    report_id: u32,
    report_name_ptr: *const u8,
    report_name_len: usize,
    site_ptr: *const u8,
    site_len: usize,
) -> i32 {
    // SAFETY: Caller passes valid static string slices.
    let fallback_name = unsafe { lossy_string_from_raw(report_name_ptr, report_name_len) };
    // SAFETY: Caller passes valid static string slices.
    let site = unsafe { lossy_string_from_raw(site_ptr, site_len) };

    let inactive_name = with_report_table_mut(|tbl| match tbl.get_mut(&report_id) {
        Some(rep) if rep.lifecycle == ReportLifecycleState::Active => {
            rep.queue.clear();
            if rep.flags.has(ReportFlags::HAS_GENERATED) {
                rep.queue.push_back(ReportPhase::UsePriorControls);
                for lvl in (0..rep.controls.len()).rev() {
                    let ci =
                        coblang_report::ControlLevelIndex::new(u16::try_from(lvl).unwrap_or(0));
                    for (g_idx, g) in rep.groups.iter().enumerate() {
                        if g.kind == ReportGroupKind::ControlFooting(ci) {
                            rep.queue.push_back(ReportPhase::BeginGroup {
                                group_idx: g_idx,
                                on_fresh_page: false,
                            });
                        }
                    }
                    rep.queue.push_back(ReportPhase::RollAndResetSums(lvl));
                }
                rep.queue.push_back(ReportPhase::UseCurrentControls);
                rep.queue.push_back(ReportPhase::FinalFootings);
                rep.queue.push_back(ReportPhase::FinishTerminate);
            } else {
                rep.lifecycle = ReportLifecycleState::Inactive;
            }
            None
        }
        Some(rep) if !rep.report_name.is_empty() => Some(rep.report_name.clone()),
        _ => Some(fallback_name),
    });

    if let Some(rname) = inactive_name {
        let _ignored = writeln!(
            crate::cob_lifecycle_abi::HostStderrWriter,
            "libcob: {site}: error: TERMINATE {rname} but no INITIATE was done"
        );
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
        if implicit_close_open_files_with_warning(&site) {
            crate::exit_process_flushing_coverage(1);
        }
        return 1;
    }
    0
}

/// Advances the report stepper to the next MLIR callback action, writing `*out_group_idx`,
/// `*out_page_counter`, and `*out_line_counter`.
///
/// # Arguments
///
/// * `report_id` - Report handle ID.
/// * `out_group_idx` - Output group index for the returned action.
/// * `out_page_counter` - Live `PAGE-COUNTER` output pointer.
/// * `out_line_counter` - Live `LINE-COUNTER` output pointer.
///
/// # Safety
///
/// Output pointers must be non-null writable `i32` addresses.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI stepper entrypoint for M18 Report Writer."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_report_next_step(
    report_id: u32,
    out_group_idx: *mut i32,
    out_page_counter: *mut i32,
    out_line_counter: *mut i32,
) -> i32 {
    with_report_table_mut(|tbl| {
        let Some(rep) = tbl.get_mut(&report_id) else {
            return REPORT_STEP_DONE;
        };
        let code = advance_internal_phases(rep, out_group_idx);
        if !out_page_counter.is_null() {
            // SAFETY: Caller passes stack/register slot pointer.
            unsafe { *out_page_counter = i32::try_from(rep.page_counter).unwrap_or(i32::MAX) };
        }
        if !out_line_counter.is_null() {
            // SAFETY: Caller passes stack/register slot pointer.
            unsafe { *out_line_counter = i32::try_from(rep.line_counter).unwrap_or(i32::MAX) };
        }
        code
    })
}

/// Rolls subordinate `SUM` counters into parent counters at `lvl` and zeroes counters with `reset_ctrl >= lvl`.
///
/// # Arguments
///
/// * `rep` - Active [`ManagedReport`].
/// * `lvl` - Breaking control hierarchy level index.
pub(super) fn roll_and_reset_sums(rep: &mut ManagedReport, lvl: usize) {
    let roll_pairs: Vec<(usize, Vec<usize>)> = rep
        .sum_configs
        .iter()
        .enumerate()
        .filter(|&(_, sc)| sc.owner_ctrl < lvl)
        .map(|(idx, sc)| (idx, sc.rolling_from.clone()))
        .collect();
    for (idx, subs) in roll_pairs {
        for sub_i in subs {
            if rep
                .sum_configs
                .get(sub_i)
                .is_some_and(|s| s.owner_ctrl == lvl)
            {
                let delta = rep
                    .sum_values
                    .get(sub_i)
                    .copied()
                    .unwrap_or(FixedDecimal::ZERO);
                for acc in rep.sum_values.iter_mut().skip(idx).take(1) {
                    *acc = acc.checked_add(&delta).map_or(*acc, |(next, _)| next);
                }
            }
        }
    }
    let is_field_ctrl = rep.controls.get(lvl).is_some_and(|c| c.live_addr != 0);
    for (val, sc) in rep.sum_values.iter_mut().zip(&rep.sum_configs) {
        if (is_field_ctrl || sc.reset_ctrl > lvl) && sc.reset_ctrl >= lvl {
            *val = FixedDecimal::ZERO;
        }
    }
}

/// Queues `PageFooting` and `ReportFooting` groups at the end of `TERMINATE`.
///
/// # Arguments
///
/// * `rep` - Active [`ManagedReport`].
pub(super) fn queue_final_footings(rep: &mut ManagedReport) {
    let footing_groups = if rep.emitted_line_on_page > 0 {
        rep.find_all_groups(ReportGroupKind::PageFooting)
    } else {
        Vec::new()
    };
    let report_footings = rep.find_all_groups(ReportGroupKind::ReportFooting);
    if footing_groups.is_empty() {
        for &rf_idx in report_footings.iter().rev() {
            rep.queue.push_front(ReportPhase::BeginGroup {
                group_idx: rf_idx,
                on_fresh_page: false,
            });
        }
    } else {
        if !report_footings.is_empty() {
            rep.flags.set_to(ReportFlags::SKIP_FINAL_PAD, true);
            for &rf_idx in report_footings.iter().rev() {
                rep.queue.push_front(ReportPhase::BeginGroup {
                    group_idx: rf_idx,
                    on_fresh_page: true,
                });
            }
            rep.queue.push_front(ReportPhase::StartFreshPage);
        }
        for &pf_idx in footing_groups.iter().rev() {
            rep.queue.push_front(ReportPhase::BeginGroup {
                group_idx: pf_idx,
                on_fresh_page: false,
            });
        }
    }
}

/// Processes non-interactive internal phases until reaching an MLIR callback action or `DONE`.
///
/// # Arguments
///
/// * `rep` - Active [`ManagedReport`].
/// * `out_group_idx` - Output pointer receiving the pending group or detail index.
#[expect(
    unsafe_code,
    reason = "Writes control snapshots and `*out_group_idx` to caller-owned addresses."
)]
pub(super) fn advance_internal_phases(rep: &mut ManagedReport, out_group_idx: *mut i32) -> i32 {
    while let Some(phase) = rep.queue.pop_front() {
        match phase {
            ReportPhase::UsePriorControls => {
                for c in &rep.controls {
                    if c.live_addr != 0 && c.prior_bytes.len() == c.live_len {
                        let dst = core::ptr::with_exposed_provenance_mut::<u8>(c.live_addr);
                        // SAFETY: `live_addr` points to active Working-Storage / File-Section field during statement.
                        unsafe {
                            core::ptr::copy_nonoverlapping(c.prior_bytes.as_ptr(), dst, c.live_len);
                        };
                    }
                }
            }
            ReportPhase::UseCurrentControls => {
                for c in &mut rep.controls {
                    if c.live_addr != 0 {
                        let dst = core::ptr::with_exposed_provenance_mut::<u8>(c.live_addr);
                        let n = c.current_bytes.len().min(c.live_len);
                        // SAFETY: `live_addr` points to active Working-Storage / File-Section field during statement.
                        unsafe {
                            core::ptr::copy_nonoverlapping(c.current_bytes.as_ptr(), dst, n);
                        };
                    }
                    c.prior_bytes.clone_from(&c.current_bytes);
                }
                rep.group_indicate_ready.fill(true);
            }
            ReportPhase::RollAndResetSums(lvl) => roll_and_reset_sums(rep, lvl),
            ReportPhase::StartFreshPage => {
                rep.pad_page_to_limit();
                rep.page_counter = rep.page_counter.saturating_add(1);
                rep.line_counter = 0;
                rep.emitted_line_on_page = 0;
                rep.flags.set_to(ReportFlags::BODY_EMITTED_ON_PAGE, false);
                rep.flags.set_to(ReportFlags::PH_PRESENTED_ON_PAGE, false);
                rep.flags.set_to(ReportFlags::PF_PRESENTED_ON_PAGE, false);
                rep.flags.set_to(ReportFlags::DEFERRED_NEXT_PAGE, false);
                rep.flags.set_to(ReportFlags::AFTER_NEW_PAGE, true);
                rep.group_indicate_ready.fill(true);
            }
            ReportPhase::BeginGroup {
                group_idx,
                on_fresh_page,
            } => {
                rep.pending_group = group_idx;
                rep.flags
                    .set_to(ReportFlags::PENDING_FRESH_PAGE, on_fresh_page);
                rep.collected_specs.clear();
                rep.flags.set_to(ReportFlags::SUPPRESS_CURRENT_GROUP, false);
                if !out_group_idx.is_null() {
                    // SAFETY: Valid caller-owned `i32` slot.
                    unsafe { *out_group_idx = i32::try_from(group_idx).unwrap_or(0) };
                }
                return REPORT_STEP_CHECK_GATE;
            }
            ReportPhase::RunHook { group_idx, targets } => {
                rep.pending_group = group_idx;
                rep.render_targets = targets;
                rep.flags.set_to(ReportFlags::SUPPRESS_CURRENT_GROUP, false);
                if !out_group_idx.is_null() {
                    // SAFETY: Valid caller-owned `i32` slot.
                    unsafe { *out_group_idx = i32::try_from(group_idx).unwrap_or(0) };
                }
                return REPORT_STEP_RUN_HOOK;
            }
            ReportPhase::RenderPrepared { group_idx, targets } => {
                rep.pending_group = group_idx;
                rep.render_targets = targets;
                rep.render_line_cursor = 0;
                rep.rendered_lines.clear();
                if !out_group_idx.is_null() {
                    // SAFETY: Valid caller-owned `i32` slot.
                    unsafe { *out_group_idx = i32::try_from(group_idx).unwrap_or(0) };
                }
                return REPORT_STEP_RENDER_GROUP;
            }
            ReportPhase::AccumulateSums(detail_idx) => {
                rep.pending_group = usize::try_from(detail_idx).unwrap_or(usize::MAX);
                if !out_group_idx.is_null() {
                    // SAFETY: Valid caller-owned `i32` slot.
                    unsafe { *out_group_idx = detail_idx };
                }
                return REPORT_STEP_ACCUM_SUMS;
            }
            ReportPhase::FinalFootings => queue_final_footings(rep),
            ReportPhase::FinishTerminate => {
                if !rep.flags.has(ReportFlags::SKIP_FINAL_PAD) {
                    rep.pad_page_to_limit();
                }
                rep.lifecycle = ReportLifecycleState::Inactive;
            }
        }
    }
    REPORT_STEP_DONE
}
