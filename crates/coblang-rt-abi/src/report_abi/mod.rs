//! Audited C-ABI entrypoints (`libcoblang_rt`) for Milestone M18 Declarative `REPORT SECTION`
//! (`INITIATE`, `GENERATE`, `TERMINATE`, `SUPPRESS PRINTING`, `USE BEFORE REPORTING`, `SUM`, and pagination).

#![deny(clippy::indexing_slicing)]

/// Submodule `page_engine_abi` of `report_abi`.
mod page_engine_abi;
/// Submodule `schema_and_controls_abi` of `report_abi`.
mod schema_and_controls_abi;

use coblang_decimal::FixedDecimal;
use coblang_report::{PageLimits, ReportGroupKind, ReportLifecycleState};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

pub use self::page_engine_abi::{
    coblang_rt_report_add_sum_ascii, coblang_rt_report_after_hook,
    coblang_rt_report_begin_render_line, coblang_rt_report_check_after_new,
    coblang_rt_report_collect_line_spec, coblang_rt_report_finish_collect,
    coblang_rt_report_finish_render_group, coblang_rt_report_put_item,
    coblang_rt_report_submit_gate, coblang_rt_report_suppress, coblang_rt_report_sync_sum_field,
};
pub use self::schema_and_controls_abi::{
    coblang_rt_report_begin_generate, coblang_rt_report_begin_terminate,
    coblang_rt_report_config_group, coblang_rt_report_config_sum,
    coblang_rt_report_config_sum_link, coblang_rt_report_init_schema, coblang_rt_report_initiate,
    coblang_rt_report_next_step, coblang_rt_report_set_dynamic_env,
    coblang_rt_report_snapshot_control, reset_report_runtime_state,
};

/// Stepper action code: all pending steps for the current `GENERATE` / `TERMINATE` completed.
pub const REPORT_STEP_DONE: i32 = 0;

/// Stepper action code: evaluate group root `PRESENT WHEN` / `AFTER NEW` for `*out_group_idx`.
pub const REPORT_STEP_CHECK_GATE: i32 = 1;

/// Stepper action code: collect visible line specs (dry-run) for `*out_group_idx` to resolve pagination.
pub const REPORT_STEP_COLLECT_LINES: i32 = 2;

/// Stepper action code: run `USE BEFORE REPORTING` COBOL declarative for `*out_group_idx`.
pub const REPORT_STEP_RUN_HOOK: i32 = 3;

/// Stepper action code: render prepared lines & items for `*out_group_idx`.
pub const REPORT_STEP_RENDER_GROUP: i32 = 4;

/// Stepper action code: accumulate `SUM` addends for `*out_group_idx` (`-1` for summary `GENERATE`).
pub const REPORT_STEP_ACCUM_SUMS: i32 = 5;

///Configured `NEXT GROUP` rule on a report group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RtNextGroup {
    /// No `NEXT GROUP` clause.
    None,
    /// `NEXT GROUP IS n`.
    Absolute(u32),
    /// `NEXT GROUP IS PLUS n`.
    Relative(u32),
    /// `NEXT GROUP NEXT PAGE`.
    NextPage,
}

/// Configured group metadata inside [`ManagedReport`].
#[derive(Debug, Clone)]
struct RtGroupConfig {
    /// Uppercase group name (empty if unnamed).
    name: String,
    /// Group role (`RH`, `PH`, `CH(i)`, `DE`, `CF(i)`, `PF`, `RF`).
    kind: ReportGroupKind,
    /// `NEXT GROUP` rule.
    next_group: RtNextGroup,
    /// Whether a `USE BEFORE REPORTING` hook is bound to this group.
    has_hook: bool,
}

/// Configured `SUM` counter metadata inside [`ManagedReport`].
#[derive(Debug, Clone)]
struct RtSumConfig {
    /// Owning control level index.
    owner_ctrl: usize,
    /// `RESET ON` control level index.
    reset_ctrl: usize,
    /// Subordinate `SUM` counter indices rolled into this counter on control footing break.
    rolling_from: Vec<usize>,
    /// Optional uppercase `UPON` detail group filter names (empty = all details + summary).
    upon_details: Vec<String>,
}

/// Live control field binding (`prior_bytes`, `current_bytes`, and live COBOL storage pointer).
#[derive(Debug, Clone)]
struct RtControlSlot {
    /// Control value captured on the previous `GENERATE`.
    prior_bytes: Vec<u8>,
    /// Control value captured at the start of the current `GENERATE` / `TERMINATE`.
    current_bytes: Vec<u8>,
    /// Live COBOL storage address + length (`(0, 0)` for `FINAL`).
    live_addr: usize,
    /// Live COBOL storage byte length.
    live_len: usize,
}

/// Line positioning kind passed from MLIR during Pass A (`COLLECT_LINES`) and Pass B (`RENDER_GROUP`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RtLineSpec {
    /// `LINE n` (1-based absolute).
    Absolute(u32),
    /// `LINE PLUS n` (relative offset).
    Relative(u32),
    /// `LINE n NEXT PAGE`.
    OnNextPage(u32),
}

/// Pending line buffer constructed during `REPORT_STEP_RENDER_GROUP`.
#[derive(Debug, Clone)]
struct ActiveRenderLine {
    /// Target 1-based page line number resolved by Pass A.
    target_line: u32,
    /// Horizontal character buffer (1-based column 1 at index 0).
    buf: Vec<u8>,
    /// 1-based rightmost column written by the previous item on this line (`0` initially).
    right_col_1based: u32,
}

/// Queued internal state-machine phase inside [`ManagedReport`].
#[derive(Debug, Clone)]
enum ReportPhase {
    /// Restore `prior_bytes` into live COBOL control variables before `CF` hooks & rendering.
    UsePriorControls,
    /// Restore `current_bytes` into live COBOL control variables after `CF` sequence completes.
    UseCurrentControls,
    /// Roll and reset `SUM` counters at `ctrl_idx` after `CF(ctrl_idx)` completes.
    RollAndResetSums(usize),
    /// Begin presenting group `group_idx` (`is_overflow_retry` = already on a fresh page).
    BeginGroup {
        /// Group index in `groups`.
        group_idx: usize,
        /// `true` after an overflow page break has already been performed.
        on_fresh_page: bool,
    },
    /// Run `USE BEFORE REPORTING` hook for `group_idx` with pre-resolved `targets`.
    RunHook {
        /// Group index.
        group_idx: usize,
        /// Resolved 1-based line targets.
        targets: Vec<u32>,
    },
    /// Render `group_idx` onto `targets`.
    RenderPrepared {
        /// Group index.
        group_idx: usize,
        /// Resolved 1-based line targets.
        targets: Vec<u32>,
    },
    /// Increment `PAGE-COUNTER`, reset `LINE-COUNTER = 0`, and reset `GROUP INDICATE`.
    StartFreshPage,
    /// Accumulate `SUM` addends for `detail_group_idx` (`-1` for summary `GENERATE`).
    AccumulateSums(i32),
    /// Emit final `PF` / `RF` sequence during `TERMINATE`.
    FinalFootings,
    /// Pad final page to `PAGE LIMIT` if needed and mark report `Inactive`.
    FinishTerminate,
}

/// Bitmask of lifecycle, page-emission, and pagination state flags on [`ManagedReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReportFlags(u16);

/// Complete runtime state of a single `RD` report engine.
struct ManagedReport {
    /// Original COBOL report name (`"rp"`, `"RW-FS1-REPORT-1"`).
    report_name: String,
    /// Associated COBOL `FD` connector name (`"report-file"`).
    file_name: String,
    /// Associated `SELECT ... ASSIGN` external/literal label (`"PRINTOUT"`).
    assign_label: String,
    /// Optional validated [`PageLimits`].
    page_limits: Option<PageLimits>,
    /// Dynamic or static horizontal column limit (`0` = unbounded).
    active_col_limit: usize,
    /// Active `CODE IS` prefix bytes prepended to every emitted line.
    active_code_prefix: Vec<u8>,
    /// Lifecycle state (`Inactive` or `Active`).
    lifecycle: ReportLifecycleState,
    /// Live `PAGE-COUNTER` (`1` after `INITIATE`, `0` before).
    page_counter: u32,
    /// Live `LINE-COUNTER` (`0` after `INITIATE`).
    line_counter: u32,
    /// Last emitted physical line number on the current page (`0` when page is empty).
    emitted_line_on_page: u32,
    /// Packed boolean state flags.
    flags: ReportFlags,
    /// Control hierarchy slots (`0` = most major / `FINAL`).
    controls: Vec<RtControlSlot>,
    /// `SUM` counter configurations.
    sum_configs: Vec<RtSumConfig>,
    /// Exact accumulated `FixedDecimal` values per `SUM` counter.
    sum_values: Vec<FixedDecimal>,
    /// Configured report groups (`0..groups.len()`).
    groups: Vec<RtGroupConfig>,
    /// Per-group `GROUP INDICATE` ready flags (`true` on page start or control break).
    group_indicate_ready: Vec<bool>,
    /// Active `AFTER NEW` break flags (`true` for controls that broke on current `GENERATE`).
    after_new_controls: Vec<bool>,
    /// Pending stepper queue.
    queue: VecDeque<ReportPhase>,
    /// Active group index awaiting callback response from MLIR (`gate`, `collect`, `hook`, `render`).
    pending_group: usize,
    /// Collected `RtLineSpec`s during `REPORT_STEP_COLLECT_LINES`.
    collected_specs: Vec<RtLineSpec>,
    /// Resolved line targets for the group currently in `REPORT_STEP_RENDER_GROUP`.
    render_targets: Vec<u32>,
    /// Current line cursor (`0..render_targets.len()`) during `REPORT_STEP_RENDER_GROUP`.
    render_line_cursor: usize,
    /// Accumulated rendered lines for the current group.
    rendered_lines: Vec<ActiveRenderLine>,
}

/// Process-wide table of active and configured `RD` report instances.
static REPORT_TABLE: Mutex<BTreeMap<u32, ManagedReport>> = Mutex::new(BTreeMap::new());
