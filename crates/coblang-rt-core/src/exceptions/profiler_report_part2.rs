//! Cohesive `profiler_report_part2` submodule for `exceptions`.

use super::{ProfileFrameId, ProfileFrameSpec, ProfileNodeKind, RuntimeProfiler};

/// Static metadata and accumulated call count for a single [`ProfileFrameId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileFrameMeta {
    /// Enclosing `PROGRAM-ID` name (`%m`).
    pub module_id: String,
    /// Procedure/entry/module display name for stack traces.
    pub name: String,
    /// Enclosing `SECTION` name (`%s`).
    pub section_name: String,
    /// Enclosing paragraph name (`%p`).
    pub paragraph_name: String,
    /// Alternate `ENTRY` or `CALL` target name (`%e`).
    pub entry_name: String,
    /// Source file basename (`%f`).
    pub source_file: String,
    /// 1-based declaration line number (`%l`).
    pub line: u32,
    /// [`ProfileNodeKind`] classification (`%k`).
    pub kind: ProfileNodeKind,
    /// Total invocation count across the run unit (`%n`).
    pub call_count: u64,
    /// Accumulated tick count in nanoseconds (`%t`).
    pub total_ticks: u64,
}

/// Default call-stack depth cap for `-fprof` before emitting `[[cob_prof]] Profiling overflow`.
pub const DEFAULT_PROF_MAX_DEPTH: usize = 1024;

/// Deterministic virtual tick increment (`1,000,000 ns` = `1 ms`) per stack transition.
pub const PROF_VIRTUAL_TICK_NS: u64 = 1_000_000;

/// Default `GnuCOBOL` `COB_PROF_FORMAT` column template when unset or `"."`.
pub const DEFAULT_PROF_CSV_FORMAT: &str = "%m,%s,%p,%e,%w,%k,%t,%h,%n";

/// Strongly-typed outcome of entering a `-fprof` call-stack frame.
#[derive(Debug)]
pub enum ProfileEnterOutcome {
    /// Frame entry was recorded cleanly (or ignored after an earlier overflow abort).
    Recorded,
    /// Call-stack depth reached `max_depth`, aborting profiling with formatted `libcob:` warning text.
    OverflowWarning(String),
}

impl ProfileEnterOutcome {
    /// Returns `true` when the frame entry completed without triggering a new overflow abort.
    #[must_use]
    pub const fn is_ok(&self) -> bool {
        matches!(self, Self::Recorded)
    }

    /// Returns `true` when this call triggered a `COB_PROF_MAX_DEPTH` overflow abort.
    #[must_use]
    pub const fn is_err(&self) -> bool {
        matches!(self, Self::OverflowWarning(_))
    }

    /// Consumes `self`, returning `Some(warning_text)` when [`Self::OverflowWarning`] occurred.
    #[must_use]
    pub fn err(self) -> Option<String> {
        match self {
            Self::Recorded => None,
            Self::OverflowWarning(msg) => Some(msg),
        }
    }
}

impl Default for RuntimeProfiler {
    /// Creates an empty [`RuntimeProfiler`] with [`DEFAULT_PROF_MAX_DEPTH`].
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeProfiler {
    /// Creates an empty [`RuntimeProfiler`] with [`DEFAULT_PROF_MAX_DEPTH`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            frames: Vec::new(),
            module_order: Vec::new(),
            active_stack: Vec::new(),
            virtual_clock_ns: 0,
            max_depth: DEFAULT_PROF_MAX_DEPTH,
            aborted_on_overflow: false,
            alt_fallthrough_skip: 0,
            pending_enter_prefix: String::new(),
        }
    }

    /// Clears all recorded frames, active stack entries, virtual clock, and overflow latch.
    pub fn reset(&mut self) {
        self.frames.clear();
        self.module_order.clear();
        self.active_stack.clear();
        self.virtual_clock_ns = 0;
        self.max_depth = DEFAULT_PROF_MAX_DEPTH;
        self.aborted_on_overflow = false;
        self.alt_fallthrough_skip = 0;
        self.pending_enter_prefix.clear();
    }

    /// Arms a skip counter for the next `count` `ALT_ENTRY` enter hooks during sequential fallthrough.
    ///
    /// # Arguments
    ///
    /// * `count` - Number of `ALT_ENTRY` enter hooks (`MODULE`, `PARAGRAPH`, `ENTRY`) to skip.
    pub const fn arm_alt_fallthrough_skip(&mut self, count: u8) {
        self.alt_fallthrough_skip = count;
    }

    /// Consumes one `ALT_ENTRY` fallthrough skip token, returning `true` when the hook should be skipped.
    pub const fn consume_alt_fallthrough_skip(&mut self) -> bool {
        if self.alt_fallthrough_skip > 0 {
            self.alt_fallthrough_skip -= 1;
            true
        } else {
            false
        }
    }

    /// Returns the innermost [`ProfileFrameId`] currently on `active_stack`, if any.
    #[must_use]
    pub fn top_frame_id(&self) -> Option<ProfileFrameId> {
        self.active_stack.last().map(|&(fid, _)| fid)
    }

    /// Returns the [`ProfileNodeKind`] and `module_id` of the innermost frame on `active_stack`, if any.
    #[must_use]
    pub fn top_frame_kind_and_module(&self) -> Option<(ProfileNodeKind, &str)> {
        let fid = self.top_frame_id()?;
        let meta = self.frames.get(fid.as_u32() as usize)?;
        Some((meta.kind, meta.module_id.as_str()))
    }

    /// Returns the 1-based declaration line of a registered `Section` frame in `module_id`, if present.
    ///
    /// # Arguments
    ///
    /// * `module_id` - Enclosing `PROGRAM-ID` (`%m`).
    /// * `section_name` - Registered `SECTION` name (`%s`).
    #[must_use]
    pub fn section_decl_line(&self, module_id: &str, section_name: &str) -> Option<u32> {
        self.frames
            .iter()
            .find(|f| {
                f.kind == ProfileNodeKind::Section
                    && f.module_id == module_id
                    && f.section_name == section_name
            })
            .map(|f| f.line)
    }

    /// Configures the maximum call-stack depth (`COB_PROF_MAX_DEPTH`).
    ///
    /// # Arguments
    ///
    /// * `max_depth` - Maximum permitted stack depth (`>= 1`).
    pub const fn set_max_depth(&mut self, max_depth: usize) {
        self.max_depth = if max_depth == 0 { 1 } else { max_depth };
    }

    /// Registers (or looks up an existing) structured profiling frame via [`ProfileFrameSpec`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Structured [`ProfileFrameSpec`] metadata.
    pub fn register_full_frame(&mut self, spec: ProfileFrameSpec<'_>) -> ProfileFrameId {
        if let Some((idx, _)) = self.frames.iter().enumerate().find(|(_, f)| {
            f.module_id == spec.module_id
                && f.section_name == spec.section_name
                && f.paragraph_name == spec.paragraph_name
                && f.entry_name == spec.entry_name
                && f.source_file == spec.source_file
                && (spec.line == 0 || f.line == spec.line)
                && f.kind == spec.kind
        }) {
            return ProfileFrameId::new(u32::try_from(idx).unwrap_or(0));
        }
        let disp_name = match spec.kind {
            ProfileNodeKind::Module => spec.module_id,
            ProfileNodeKind::Section => spec.section_name,
            ProfileNodeKind::Paragraph => spec.paragraph_name,
            ProfileNodeKind::Entry | ProfileNodeKind::Call => spec.entry_name,
        };
        let id = ProfileFrameId::new(u32::try_from(self.frames.len()).unwrap_or(0));
        self.frames.push(ProfileFrameMeta {
            module_id: String::from(spec.module_id),
            name: String::from(disp_name),
            section_name: String::from(spec.section_name),
            paragraph_name: String::from(spec.paragraph_name),
            entry_name: String::from(spec.entry_name),
            source_file: String::from(spec.source_file),
            line: spec.line,
            kind: spec.kind,
            call_count: 0,
            total_ticks: 0,
        });
        id
    }

    /// Registers (or looks up an existing) profiling frame, returning its [`ProfileFrameId`].
    ///
    /// # Arguments
    ///
    /// * `module_id` - Enclosing `PROGRAM-ID`.
    /// * `name` - Procedure/section/module name.
    /// * `source_file` - Source file basename.
    /// * `line` - 1-based declaration line.
    /// * `kind` - [`ProfileNodeKind`].
    pub fn register_frame(
        &mut self,
        module_id: &str,
        name: &str,
        source_file: &str,
        line: u32,
        kind: ProfileNodeKind,
    ) -> ProfileFrameId {
        let (sec, par, ent) = match kind {
            ProfileNodeKind::Module => ("", "", ""),
            ProfileNodeKind::Section => (name, "", ""),
            ProfileNodeKind::Paragraph => ("", name, ""),
            ProfileNodeKind::Entry | ProfileNodeKind::Call => ("", "", name),
        };
        self.register_full_frame(ProfileFrameSpec {
            module_id,
            section_name: sec,
            paragraph_name: par,
            entry_name: ent,
            source_file,
            line,
            kind,
        })
    }

    /// Records a stackless invocation hit on a `Section` or `Entry` [`ProfileFrameId`].
    ///
    /// # Arguments
    ///
    /// * `frame_id` - Target [`ProfileFrameId`].
    pub fn record_hit(&mut self, frame_id: ProfileFrameId) {
        if self.aborted_on_overflow {
            return;
        }
        if let Some(meta) = self.frames.get_mut(frame_id.as_u32() as usize) {
            meta.call_count += 1;
        }
    }

    /// Returns `true` when entering a caller `CALL` frame finds an un-popped recursive `MODULE` frame
    /// sitting directly above the caller's `PARAGRAPH` frame after an `ENTRY` implicit fallthrough.
    ///
    /// # Arguments
    ///
    /// * `incoming_id` - Candidate [`ProfileFrameId`] about to enter.
    #[must_use]
    pub(super) fn should_unwind_dangling_entry_module(&self, incoming_id: ProfileFrameId) -> bool {
        self.frames
            .get(incoming_id.as_u32() as usize)
            .filter(|m| m.kind == ProfileNodeKind::Call && !m.paragraph_name.is_empty())
            .is_some_and(|in_meta| {
                self.active_stack
                    .split_last()
                    .is_some_and(|(&(top_id, _), below)| {
                        below.last().is_some_and(|&(caller_id, _)| {
                            self.frames
                                .get(top_id.as_u32() as usize)
                                .zip(self.frames.get(caller_id.as_u32() as usize))
                                .is_some_and(|(top_meta, caller_meta)| {
                                    top_meta.kind == ProfileNodeKind::Module
                                        && top_meta.module_id == in_meta.module_id
                                        && caller_meta.kind == ProfileNodeKind::Paragraph
                                        && caller_meta.module_id == in_meta.module_id
                                        && caller_meta.paragraph_name == in_meta.paragraph_name
                                })
                        })
                    })
            })
    }

    /// Enters `frame_id` advancing the internal deterministic [`PROF_VIRTUAL_TICK_NS`] clock.
    ///
    /// # Arguments
    ///
    /// * `frame_id` - Entered [`ProfileFrameId`].
    /// * `call_site_file` - Source file at the call site.
    /// * `call_site_line` - 1-based line number at the call site.
    #[must_use]
    pub fn enter_frame_tick(
        &mut self,
        frame_id: ProfileFrameId,
        call_site_file: &str,
        call_site_line: u32,
    ) -> ProfileEnterOutcome {
        self.pending_enter_prefix.clear();
        if !self.aborted_on_overflow && self.should_unwind_dangling_entry_module(frame_id) {
            self.pending_enter_prefix = self.render_current_stack_line("EXIT").unwrap_or_default();
            let _ignored = self.pop_top_frame_tick_inner();
        }
        let ts = self.virtual_clock_ns;
        match self.enter_frame(frame_id, call_site_file, call_site_line, ts) {
            ProfileEnterOutcome::Recorded => {
                if !self.aborted_on_overflow {
                    self.virtual_clock_ns =
                        self.virtual_clock_ns.saturating_add(PROF_VIRTUAL_TICK_NS);
                }
                ProfileEnterOutcome::Recorded
            }
            ProfileEnterOutcome::OverflowWarning(msg) => ProfileEnterOutcome::OverflowWarning(msg),
        }
    }

    /// Pops only the single innermost frame from `active_stack` advancing [`PROF_VIRTUAL_TICK_NS`].
    pub fn pop_top_frame_tick(&mut self) -> bool {
        self.pending_enter_prefix.clear();
        self.pop_top_frame_tick_inner()
    }

    /// Pops the innermost frame from `active_stack` without clearing `pending_enter_prefix`.
    pub(super) fn pop_top_frame_tick_inner(&mut self) -> bool {
        if self.aborted_on_overflow {
            return false;
        }
        let Some((top_id, start_ns)) = self.active_stack.pop() else {
            return false;
        };
        let now_ns = self.virtual_clock_ns;
        self.virtual_clock_ns = self.virtual_clock_ns.saturating_add(PROF_VIRTUAL_TICK_NS);
        self.credit_elapsed_to_frame_and_section(top_id, now_ns.saturating_sub(start_ns));
        true
    }

    /// Leaves `frame_id` advancing [`PROF_VIRTUAL_TICK_NS`] on each unwound stack frame.
    ///
    /// # Arguments
    ///
    /// * `frame_id` - Exiting [`ProfileFrameId`].
    pub fn leave_frame_tick(&mut self, frame_id: ProfileFrameId) {
        self.pending_enter_prefix.clear();
        if self.aborted_on_overflow {
            return;
        }
        while let Some((top_id, start_ns)) = self.active_stack.pop() {
            let now_ns = self.virtual_clock_ns;
            self.virtual_clock_ns = self.virtual_clock_ns.saturating_add(PROF_VIRTUAL_TICK_NS);
            self.credit_elapsed_to_frame_and_section(top_id, now_ns.saturating_sub(start_ns));
            if top_id == frame_id {
                break;
            }
        }
    }

    /// Enters `frame_id` at `now_ns`; returns [`ProfileEnterOutcome::OverflowWarning`] if `max_depth` is exceeded.
    ///
    /// # Arguments
    ///
    /// * `frame_id` - Entered [`ProfileFrameId`].
    /// * `call_site_file` - Source file at the call site.
    /// * `call_site_line` - 1-based line number at the call site.
    /// * `now_ns` - Monotonic timestamp in nanoseconds.
    #[must_use]
    pub fn enter_frame(
        &mut self,
        frame_id: ProfileFrameId,
        call_site_file: &str,
        call_site_line: u32,
        now_ns: u64,
    ) -> ProfileEnterOutcome {
        use core::fmt::Write as _;
        if self.aborted_on_overflow {
            return ProfileEnterOutcome::Recorded;
        }
        if self.active_stack.len() >= self.max_depth {
            self.aborted_on_overflow = true;
            let depth = self.active_stack.len();
            let mut msg = format!(
                "libcob: {call_site_file}:{call_site_line}: warning: [[cob_prof]] Profiling overflow at {depth} calls, aborting profiling.\n\
                 libcob: {call_site_file}:{call_site_line}: warning:   Last {depth} calls on stack:\n"
            );
            for &(fid, _) in self.active_stack.iter().rev() {
                if let Some(meta) = self.frames.get(fid.as_u32() as usize) {
                    let _ignored = writeln!(
                        msg,
                        "libcob: {call_site_file}:{call_site_line}: warning:   * {} at {}:{}",
                        meta.name, meta.source_file, meta.line
                    );
                }
            }
            self.active_stack.clear();
            return ProfileEnterOutcome::OverflowWarning(msg);
        }
        if let Some(meta) = self.frames.get_mut(frame_id.as_u32() as usize) {
            meta.call_count += 1;
            let mid = meta.module_id.clone();
            if !self.module_order.iter().any(|m| m == &mid) {
                self.module_order.push(mid);
            }
        }
        self.active_stack.push((frame_id, now_ns));
        ProfileEnterOutcome::Recorded
    }

    /// Leaves the top frame on `active_stack` (matching up to `frame_id` on multi-level `EXIT SECTION`/`GOBACK`).
    ///
    /// # Arguments
    ///
    /// * `frame_id` - Exiting [`ProfileFrameId`].
    /// * `now_ns` - Monotonic timestamp in nanoseconds.
    pub fn leave_frame(&mut self, frame_id: ProfileFrameId, now_ns: u64) {
        if self.aborted_on_overflow {
            return;
        }
        while let Some((top_id, start_ns)) = self.active_stack.pop() {
            self.credit_elapsed_to_frame_and_section(top_id, now_ns.saturating_sub(start_ns));
            if top_id == frame_id {
                break;
            }
        }
    }

    /// Credits `elapsed` nanoseconds to `top_id` and (when `top_id` is a `Paragraph`) to its parent `Section`,
    /// skipping recursive inner activations while an outer activation of `top_id` remains on `active_stack`.
    ///
    /// # Arguments
    ///
    /// * `top_id` - Completed [`ProfileFrameId`].
    /// * `elapsed` - Elapsed nanoseconds.
    pub(super) fn credit_elapsed_to_frame_and_section(
        &mut self,
        top_id: ProfileFrameId,
        elapsed: u64,
    ) {
        if self
            .active_stack
            .iter()
            .any(|&(anc_id, _)| anc_id == top_id)
        {
            return;
        }
        let mut parent_sec: Option<(String, String)> = None;
        if let Some(meta) = self.frames.get_mut(top_id.as_u32() as usize) {
            meta.total_ticks = meta.total_ticks.saturating_add(elapsed);
            if meta.kind == ProfileNodeKind::Paragraph && !meta.section_name.is_empty() {
                parent_sec = Some((meta.module_id.clone(), meta.section_name.clone()));
            }
        }
        if let Some((mod_id, sec_name)) = parent_sec
            && let Some(sec_meta) = self.frames.iter_mut().find(|f| {
                f.kind == ProfileNodeKind::Section
                    && f.module_id == mod_id
                    && f.section_name == sec_name
            })
        {
            sec_meta.total_ticks = sec_meta.total_ticks.saturating_add(elapsed);
        }
    }

    /// Formats the current `active_stack` chain with trailing `action` without consulting `pending_enter_prefix`.
    ///
    /// # Arguments
    ///
    /// * `action` - `"ENTER"` or `"EXIT"`.
    #[must_use]
    pub(super) fn render_current_stack_line(&self, action: &str) -> Option<String> {
        use core::fmt::Write as _;
        if self.aborted_on_overflow || self.active_stack.is_empty() {
            return None;
        }
        let mut out = String::new();
        for &(fid, _) in &self.active_stack {
            if let Some(m) = self.frames.get(fid.as_u32() as usize) {
                let _ignored = write!(
                    out,
                    "{} ({}:{} {}) -> ",
                    m.name,
                    m.source_file,
                    m.line,
                    m.kind.label()
                );
            }
        }
        out.push_str(action);
        out.push('\n');
        Some(out)
    }

    /// Formats the active stack chain for `COB_PROF_TRACE` live trace (`"a (f:1 MODULE) -> ENTER\n"`).
    ///
    /// # Arguments
    ///
    /// * `action` - `"ENTER"` or `"EXIT"`.
    #[must_use]
    pub fn format_stack_trace_line(&self, action: &str) -> Option<String> {
        let cur = self.render_current_stack_line(action)?;
        if action == "ENTER" && !self.pending_enter_prefix.is_empty() {
            Some(format!("{}{cur}", self.pending_enter_prefix))
        } else {
            Some(cur)
        }
    }

    /// Returns `true` if profiling recorded at least one frame and did not abort on overflow.
    #[must_use]
    pub fn can_emit_csv(&self) -> bool {
        !self.aborted_on_overflow && self.frames.iter().any(|f| f.call_count > 0)
    }

    /// Renders the legacy 7-column CSV profiling table (`module,name,source,line,kind,calls,ticks\n`).
    #[must_use]
    pub fn render_csv(&self) -> String {
        use core::fmt::Write as _;
        let mut csv = String::from("module,name,source,line,kind,calls,ticks\n");
        for f in &self.frames {
            if f.call_count > 0 {
                let _ignored = writeln!(
                    csv,
                    "{},{},{},{},{},{},{}",
                    f.module_id,
                    f.name,
                    f.source_file,
                    f.line,
                    f.kind.label(),
                    f.call_count,
                    f.total_ticks
                );
            }
        }
        csv
    }

    /// Renders a `GnuCOBOL`-compatible CSV profiling table honoring `COB_PROF_FORMAT`.
    ///
    /// # Arguments
    ///
    /// * `format_spec` - Optional `COB_PROF_FORMAT` template (defaults to [`DEFAULT_PROF_CSV_FORMAT`]).
    /// * `pid` - Process identifier substituted for `%i`.
    #[must_use]
    pub fn render_csv_formatted(&self, format_spec: Option<&str>, pid: u32) -> String {
        let fmt_str = match format_spec.map(str::trim) {
            Some(s) if !s.is_empty() && s != "." => s,
            _ => DEFAULT_PROF_CSV_FORMAT,
        };
        let mut csv = expand_prof_template_header(fmt_str);
        csv.push('\n');
        for mod_id in self.module_order.iter().rev() {
            for f in &self.frames {
                if &f.module_id == mod_id {
                    csv.push_str(&expand_prof_template_row(fmt_str, f, pid));
                    csv.push('\n');
                }
            }
        }
        csv
    }
}

/// Expands `COB_PROF_FORMAT` `%` placeholders into the CSV header line.
///
/// # Arguments
///
/// * `fmt_str` - Raw `COB_PROF_FORMAT` pattern.
#[must_use]
pub(super) fn expand_prof_template_header(fmt_str: &str) -> String {
    let mut out = String::with_capacity(fmt_str.len() * 2);
    let mut chars = fmt_str.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.next() {
                Some('i') => out.push_str("pid"),
                Some('m') => out.push_str("program-id"),
                Some('s') => out.push_str("section"),
                Some('p') => out.push_str("paragraph"),
                Some('e') => out.push_str("entry"),
                Some('f') => out.push_str("file"),
                Some('l') => out.push_str("line"),
                Some('w') => out.push_str("location"),
                Some('k') => out.push_str("kind"),
                Some('t') => out.push_str("time-ns"),
                Some('h') => out.push_str("time"),
                Some('n') => out.push_str("ncalls"),
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Expands `COB_PROF_FORMAT` `%` placeholders for a single [`ProfileFrameMeta`] data row.
///
/// # Arguments
///
/// * `fmt_str` - Raw `COB_PROF_FORMAT` pattern.
/// * `f` - Frame metadata row.
/// * `pid` - Process identifier for `%i`.
#[must_use]
pub(super) fn expand_prof_template_row(fmt_str: &str, f: &ProfileFrameMeta, pid: u32) -> String {
    use core::fmt::Write as _;
    let mut out = String::with_capacity(fmt_str.len() * 2);
    let mut chars = fmt_str.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.next() {
                Some('i') => {
                    let _ignored = write!(out, "{pid}");
                }
                Some('m') => out.push_str(&f.module_id),
                Some('s') => out.push_str(&f.section_name),
                Some('p') => out.push_str(&f.paragraph_name),
                Some('e') => out.push_str(&f.entry_name),
                Some('f') => out.push_str(&f.source_file),
                Some('l') => {
                    let _ignored = write!(out, "{}", f.line);
                }
                Some('w') => {
                    let _ignored = write!(out, "{}:{}", f.source_file, f.line);
                }
                Some('k') => out.push_str(f.kind.csv_kind_label()),
                Some('t') => {
                    let _ignored = write!(out, "{}", f.total_ticks);
                }
                Some('h') => {
                    let ms = f.total_ticks / 1_000_000;
                    let _ignored = write!(out, "{}.{:03} s", ms / 1000, ms % 1000);
                }
                Some('n') => {
                    let _ignored = write!(out, "{}", f.call_count);
                }
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}
