//! Cohesive `variable_dump` submodule for `exceptions`.

use super::runtime_state::pad_ascii_31;
use super::{
    DEBUG_ITEM_HEADER_LEN, DebugItemState, EXCEPTION_CATALOG, ExceptionCode, ExceptionRuntimeState,
    RuntimeProfiler, RuntimeTraceTracker, TurnCheckingMode,
};
use coblang_common::{CoblangError, Result};

/// Re-entrancy guard state for `DECLARATIVES` `USE AFTER EXCEPTION` procedures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeclarativeGuardState {
    /// Normal procedure execution (declarative dispatch permitted).
    Idle,
    /// Currently executing inside a declarative section (nested `USE` triggers `EC-FLOW-USE`).
    InDeclarative,
}

/// Continuation target recorded by a `RESUME` statement inside an active `USE` declarative.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResumeTarget {
    /// No `RESUME` executed inside the active declarative.
    Unset,
    /// `RESUME [AT NEXT STATEMENT]` — resume immediately after the raising statement.
    NextStatement,
    /// `RESUME AT <procedure-name>` — branch to target paragraph/section index.
    ProcedureId(u32),
}

/// Snapshot of the most recently raised exception for `FUNCTION EXCEPTION-*` intrinsics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionRecord {
    /// Raised [`ExceptionCode`].
    pub code: ExceptionCode,
    /// Statement verb name (e.g. `"DIVIDE"`, `"READ"`, `"ALLOCATE"`).
    pub statement: String,
    /// `PROGRAM-ID; paragraph/section; line` location string for `FUNCTION EXCEPTION-LOCATION`.
    pub location: String,
    /// Associated file connector name (`""` for non-I/O exceptions) for `FUNCTION EXCEPTION-FILE`.
    pub file_name: String,
}

impl Default for ExceptionRuntimeState {
    /// Creates a clean [`ExceptionRuntimeState`] with checking initially disabled and no active exception.
    fn default() -> Self {
        Self::new()
    }
}

impl ExceptionRuntimeState {
    /// Creates a clean [`ExceptionRuntimeState`] with all `>>TURN` bits cleared and no active exception.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            enabled_bits: [0; 3],
            location_bits: [0; 3],
            turn_stack: Vec::new(),
            last_record: None,
            last_io_status: *b"00",
            declarative_guard: DeclarativeGuardState::Idle,
            resume_target: ResumeTarget::Unset,
            trace: RuntimeTraceTracker::new(),
            profiler: RuntimeProfiler::new(),
        }
    }

    /// Resets `>>TURN` masks, `>>PUSH` stack, `LAST EXCEPTION`, I/O status, `RESUME`, and declarative guard.
    pub fn reset(&mut self) {
        self.enabled_bits = [0; 3];
        self.location_bits = [0; 3];
        self.turn_stack.clear();
        self.last_record = None;
        self.last_io_status = *b"00";
        self.declarative_guard = DeclarativeGuardState::Idle;
        self.resume_target = ResumeTarget::Unset;
        self.trace.reset();
        self.profiler.reset();
    }

    /// Returns a shared reference to the run-unit [`RuntimeTraceTracker`].
    #[must_use]
    pub const fn trace(&self) -> &RuntimeTraceTracker {
        &self.trace
    }

    /// Returns an exclusive reference to the run-unit [`RuntimeTraceTracker`].
    pub const fn trace_mut(&mut self) -> &mut RuntimeTraceTracker {
        &mut self.trace
    }

    /// Returns a shared reference to the run-unit [`RuntimeProfiler`].
    #[must_use]
    pub const fn profiler(&self) -> &RuntimeProfiler {
        &self.profiler
    }

    /// Returns an exclusive reference to the run-unit [`RuntimeProfiler`].
    pub const fn profiler_mut(&mut self) -> &mut RuntimeProfiler {
        &mut self.profiler
    }

    /// Clears `LAST EXCEPTION` and resets `last_io_status` to `"00"` (`SET LAST EXCEPTION TO OFF`).
    pub fn clear_last_exception(&mut self) {
        self.last_record = None;
        self.last_io_status = *b"00";
    }

    /// Pushes the active `(enabled_bits, location_bits)` `>>TURN` mask snapshot onto `turn_stack`.
    pub fn push_turn_state(&mut self) {
        self.turn_stack
            .push((self.enabled_bits, self.location_bits));
    }

    /// Pops and restores the most recently saved `>>TURN` mask snapshot from `turn_stack`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `turn_stack` is empty.
    pub fn pop_turn_state(&mut self) -> Result<()> {
        let (enabled, location) =
            self.turn_stack
                .pop()
                .ok_or_else(|| CoblangError::InvalidDomainValue {
                    domain_type: "ExceptionRuntimeState",
                    value: String::from("empty turn_stack"),
                    reason: String::from("unbalanced >>POP TURN on empty turn stack"),
                })?;
        self.enabled_bits = enabled;
        self.location_bits = location;
        Ok(())
    }

    /// Applies `>>TURN selector CHECKING {ON [[WITH] LOCATION] | OFF}` across all matching [`EXCEPTION_CATALOG`] entries.
    ///
    /// # Arguments
    ///
    /// * `selector` - `EC-ALL`, category (`EC-BOUND`), or leaf (`EC-BOUND-SUBSCRIPT`).
    /// * `mode` - [`TurnCheckingMode`] (`Disabled`, `Enabled`, or `EnabledWithLocation`).
    pub fn apply_turn(&mut self, selector: ExceptionCode, mode: TurnCheckingMode) {
        for spec in &EXCEPTION_CATALOG {
            if spec.code.matches_selector(selector) {
                let id = spec.code.to_abi_id();
                let bit_mask = 1_u64 << (id % 64);
                let [e0, e1, e2] = &mut self.enabled_bits;
                let ew = match id / 64 {
                    0 => e0,
                    1 => e1,
                    _ => e2,
                };
                match mode {
                    TurnCheckingMode::Enabled | TurnCheckingMode::EnabledWithLocation => {
                        *ew |= bit_mask;
                    }
                    TurnCheckingMode::Disabled => *ew &= !bit_mask,
                }
                let [l0, l1, l2] = &mut self.location_bits;
                let lw = match id / 64 {
                    0 => l0,
                    1 => l1,
                    _ => l2,
                };
                match mode {
                    TurnCheckingMode::EnabledWithLocation => *lw |= bit_mask,
                    TurnCheckingMode::Enabled | TurnCheckingMode::Disabled => *lw &= !bit_mask,
                }
            }
        }
    }

    /// Enables or disables runtime checking for `code` (expanding category selectors).
    ///
    /// # Arguments
    ///
    /// * `code` - [`ExceptionCode`] condition or category selector to configure.
    /// * `enabled` - `true` to enable runtime checking; `false` to disable checking.
    pub fn set_enabled(&mut self, code: ExceptionCode, enabled: bool) {
        let mode = if enabled {
            TurnCheckingMode::Enabled
        } else {
            TurnCheckingMode::Disabled
        };
        self.apply_turn(code, mode);
    }

    /// Returns whether runtime checking is currently enabled for `code`.
    ///
    /// # Arguments
    ///
    /// * `code` - [`ExceptionCode`] condition to query.
    #[must_use]
    pub const fn is_enabled(&self, code: ExceptionCode) -> bool {
        let id = code.to_abi_id();
        let [w0, w1, w2] = self.enabled_bits;
        let word = match id / 64 {
            0 => w0,
            1 => w1,
            _ => w2,
        };
        (word & (1_u64 << (id % 64))) != 0
    }

    /// Returns whether `WITH LOCATION` provenance capture is currently enabled for `code`.
    ///
    /// # Arguments
    ///
    /// * `code` - [`ExceptionCode`] condition to query.
    #[must_use]
    pub const fn is_location_enabled(&self, code: ExceptionCode) -> bool {
        let id = code.to_abi_id();
        let [w0, w1, w2] = self.location_bits;
        let word = match id / 64 {
            0 => w0,
            1 => w1,
            _ => w2,
        };
        (word & (1_u64 << (id % 64))) != 0
    }

    /// Records a raised [`ExceptionRecord`] into `LAST EXCEPTION` verbatim.
    ///
    /// # Arguments
    ///
    /// * `record` - Structured [`ExceptionRecord`] snapshot.
    pub fn raise(&mut self, record: ExceptionRecord) {
        self.last_io_status = *b"00";
        self.last_record = Some(record);
    }

    /// Records `record` while eliding `record.location` unless [`Self::is_location_enabled`] holds for `record.code`.
    ///
    /// # Arguments
    ///
    /// * `record` - Candidate [`ExceptionRecord`] snapshot.
    pub fn raise_respecting_turn(&mut self, mut record: ExceptionRecord) {
        if !self.is_location_enabled(record.code) {
            record.location.clear();
        }
        self.last_io_status = *b"00";
        self.last_record = Some(record);
    }

    /// Records an `EC-I-O-*` exception together with its 2-character ASCII `FILE STATUS` code.
    ///
    /// # Arguments
    ///
    /// * `io_status` - Two-byte ASCII `FILE STATUS` (e.g. `*b"35"`, `*b"10"`, `*b"23"`).
    /// * `record` - Structured [`ExceptionRecord`] snapshot containing `file_name` and `statement`.
    pub fn raise_io(&mut self, io_status: [u8; 2], mut record: ExceptionRecord) {
        if !self.is_location_enabled(record.code) {
            record.location.clear();
        }
        self.last_io_status = io_status;
        self.last_record = Some(record);
    }

    /// Records an `EC-I-O-*` exception together with its 2-character ASCII `FILE STATUS` code,
    /// preserving `record.location` unconditionally for `FUNCTION EXCEPTION-LOCATION`.
    ///
    /// # Arguments
    ///
    /// * `io_status` - Two-byte ASCII `FILE STATUS` (e.g. `*b"35"`, `*b"10"`, `*b"23"`).
    /// * `record` - Structured [`ExceptionRecord`] snapshot containing `file_name`, `statement`, and `location`.
    pub fn raise_io_verbatim(&mut self, io_status: [u8; 2], record: ExceptionRecord) {
        self.last_io_status = io_status;
        self.last_record = Some(record);
    }

    /// Records `code` with minimal metadata when raised from compact runtime helpers.
    ///
    /// # Arguments
    ///
    /// * `code` - Raised [`ExceptionCode`].
    pub fn raise_code(&mut self, code: ExceptionCode) {
        self.last_io_status = *b"00";
        self.last_record = Some(ExceptionRecord {
            code,
            statement: String::new(),
            location: String::new(),
            file_name: String::new(),
        });
    }

    /// Returns a reference to the active [`ExceptionRecord`], if any.
    #[must_use]
    pub const fn last_record(&self) -> Option<&ExceptionRecord> {
        self.last_record.as_ref()
    }

    /// Returns the 2-byte ASCII `FILE STATUS` recorded for the active I/O exception (`*b"00"` otherwise).
    #[must_use]
    pub const fn last_io_status(&self) -> [u8; 2] {
        self.last_io_status
    }

    /// Formats `FUNCTION EXCEPTION-STATUS` (31 ASCII bytes; all spaces when no exception is active).
    #[must_use]
    pub fn exception_status_31(&self) -> [u8; 31] {
        self.last_record
            .as_ref()
            .map_or([b' '; 31], |rec| rec.code.status_buffer_31())
    }

    /// Formats `FUNCTION EXCEPTION-STATEMENT` (31 uppercase space-padded ASCII bytes).
    #[must_use]
    pub fn exception_statement_31(&self) -> [u8; 31] {
        self.last_record.as_ref().map_or([b' '; 31], |rec| {
            pad_ascii_31(rec.statement.to_ascii_uppercase().as_bytes())
        })
    }

    /// Returns raw `location` string (`""` when no exception or location is active).
    #[must_use]
    pub fn exception_location(&self) -> &str {
        self.last_record
            .as_ref()
            .map_or("", |rec| rec.location.as_str())
    }

    /// Returns ISO/IEC 1989:2023 `FUNCTION EXCEPTION-LOCATION` (`" "` single space when unset).
    #[must_use]
    pub fn format_exception_location_iso(&self) -> &str {
        let loc = self.exception_location();
        if loc.is_empty() { " " } else { loc }
    }

    /// Returns raw `file_name` string (`""` when no file exception is active).
    #[must_use]
    pub fn exception_file(&self) -> &str {
        self.last_record
            .as_ref()
            .map_or("", |rec| rec.file_name.as_str())
    }

    /// Formats ISO/IEC 1989:2023 `FUNCTION EXCEPTION-FILE` (`"00"` when no I/O exception is active,
    /// else `<2-char status><file-name>`).
    #[must_use]
    pub fn format_exception_file_iso(&self) -> String {
        if self.last_io_status == *b"00" {
            return String::from("00");
        }
        let status_str = String::from_utf8_lossy(&self.last_io_status);
        let file = self.exception_file();
        let mut out = String::with_capacity(2_usize.saturating_add(file.len()));
        out.push_str(&status_str);
        out.push_str(file);
        out
    }

    /// Enters a `DECLARATIVES` `USE` handler, raising `EC-FLOW-USE` if already inside a declarative.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] after recording [`ExceptionCode::EcFlowUse`] on nested re-entry.
    pub fn enter_declarative(&mut self) -> Result<()> {
        match self.declarative_guard {
            DeclarativeGuardState::Idle => {
                self.declarative_guard = DeclarativeGuardState::InDeclarative;
                self.resume_target = ResumeTarget::Unset;
                Ok(())
            }
            DeclarativeGuardState::InDeclarative => {
                self.raise_code(ExceptionCode::EcFlowUse);
                Err(CoblangError::InvalidDomainValue {
                    domain_type: "DeclarativeGuardState",
                    value: String::from("InDeclarative"),
                    reason: String::from("recursive USE declarative invocation (EC-FLOW-USE)"),
                })
            }
        }
    }

    /// Records the [`ResumeTarget`] selected by a `RESUME` statement inside an active declarative.
    ///
    /// # Arguments
    ///
    /// * `target` - Chosen [`ResumeTarget`] (`NextStatement` or `ProcedureId`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] after raising [`ExceptionCode::EcFlowUse`] when not inside a declarative.
    pub fn set_resume_target(&mut self, target: ResumeTarget) -> Result<()> {
        match self.declarative_guard {
            DeclarativeGuardState::InDeclarative => {
                self.resume_target = target;
                Ok(())
            }
            DeclarativeGuardState::Idle => {
                self.raise_code(ExceptionCode::EcFlowUse);
                Err(CoblangError::InvalidDomainValue {
                    domain_type: "ResumeTarget",
                    value: String::from("Idle"),
                    reason: String::from("RESUME executed outside active USE declarative"),
                })
            }
        }
    }

    /// Returns the [`ResumeTarget`] most recently selected in the active or just-completed declarative.
    #[must_use]
    pub const fn resume_target(&self) -> ResumeTarget {
        self.resume_target
    }

    /// Marks completion of the active `DECLARATIVES` `USE` handler.
    pub const fn leave_declarative(&mut self) {
        self.declarative_guard = DeclarativeGuardState::Idle;
    }

    /// Returns the current [`DeclarativeGuardState`].
    #[must_use]
    pub const fn declarative_guard(&self) -> DeclarativeGuardState {
        self.declarative_guard
    }
}

/// Compile-time `SOURCE-COMPUTER ... WITH DEBUGGING MODE` program attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProgramDebugMode {
    /// Compiled with `WITH DEBUGGING MODE` (`USE FOR DEBUGGING` sections compiled in).
    WithDebuggingMode,
    /// Compiled without `WITH DEBUGGING MODE`.
    WithoutDebuggingMode,
}

/// Runtime activation override for `USE FOR DEBUGGING` declaratives (`COB_SET_DEBUG`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebugRuntimeSwitch {
    /// Follow the program's compile-time [`ProgramDebugMode`] (`COB_SET_DEBUG` unset).
    DefaultFromProgram,
    /// Explicitly enable runtime `USE FOR DEBUGGING` execution (`COB_SET_DEBUG=Y|1|ON|YES|TRUE`).
    ForceEnabled,
    /// Explicitly suppress runtime `USE FOR DEBUGGING` execution (`COB_SET_DEBUG=N|0|OFF|NO|FALSE`).
    ForceDisabled,
}

/// Parses a `COB_SET_DEBUG` environment string into [`DebugRuntimeSwitch`].
///
/// # Arguments
///
/// * `raw` - Raw environment variable string value.
#[must_use]
pub fn parse_cob_set_debug(raw: &str) -> DebugRuntimeSwitch {
    match raw.trim().to_ascii_uppercase().as_str() {
        "1" | "Y" | "YES" | "ON" | "TRUE" => DebugRuntimeSwitch::ForceEnabled,
        "0" | "N" | "NO" | "OFF" | "FALSE" => DebugRuntimeSwitch::ForceDisabled,
        _ => DebugRuntimeSwitch::DefaultFromProgram,
    }
}

impl Default for DebugItemState {
    /// Creates a space-initialized [`DebugItemState`].
    fn default() -> Self {
        Self::new()
    }
}

impl DebugItemState {
    /// Creates a space-initialized [`DebugItemState`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            debug_line: [b' '; 6],
            debug_name: [b' '; 30],
            debug_subs: [None; 3],
            debug_contents: Vec::new(),
            runtime_switch: DebugRuntimeSwitch::DefaultFromProgram,
        }
    }

    /// Resets all `DEBUG-ITEM` subfields to spaces and restores [`DebugRuntimeSwitch::DefaultFromProgram`].
    pub fn clear(&mut self) {
        self.debug_line = [b' '; 6];
        self.debug_name = [b' '; 30];
        self.debug_subs = [None; 3];
        self.debug_contents.clear();
        self.runtime_switch = DebugRuntimeSwitch::DefaultFromProgram;
    }

    /// Updates the runtime debugging switch (`COB_SET_DEBUG`).
    ///
    /// # Arguments
    ///
    /// * `switch` - Desired [`DebugRuntimeSwitch`] policy.
    pub const fn set_runtime_switch(&mut self, switch: DebugRuntimeSwitch) {
        self.runtime_switch = switch;
    }

    /// Returns the active [`DebugRuntimeSwitch`] policy.
    #[must_use]
    pub const fn runtime_switch(&self) -> DebugRuntimeSwitch {
        self.runtime_switch
    }

    /// Returns whether `USE FOR DEBUGGING` declaratives should execute for a program with `program_mode`.
    ///
    /// # Arguments
    ///
    /// * `program_mode` - Compile-time [`ProgramDebugMode`] of the executing program.
    #[must_use]
    pub const fn is_active_for_program(&self, program_mode: ProgramDebugMode) -> bool {
        match self.runtime_switch {
            DebugRuntimeSwitch::ForceEnabled => true,
            DebugRuntimeSwitch::ForceDisabled => false,
            DebugRuntimeSwitch::DefaultFromProgram => {
                matches!(program_mode, ProgramDebugMode::WithDebuggingMode)
            }
        }
    }

    /// Populates `DEBUG-ITEM` prior to invoking a `USE FOR DEBUGGING` declarative section.
    ///
    /// # Arguments
    ///
    /// * `line_str` - Source line number string (`DEBUG-LINE`).
    /// * `name` - Referenced identifier, file, or procedure name (`DEBUG-NAME`).
    /// * `subs` - Optional subscript values (`DEBUG-SUB-1..3`).
    /// * `contents` - `DEBUG-CONTENTS` payload (e.g. `"START PROGRAM"`, `"FALL THROUGH"`, or field bytes).
    pub fn populate(
        &mut self,
        line_str: &str,
        name: &str,
        subs: [Option<i16>; 3],
        contents: &[u8],
    ) {
        self.debug_line = [b' '; 6];
        for (d, &s) in self.debug_line.iter_mut().zip(line_str.as_bytes().iter()) {
            *d = s;
        }
        self.debug_name = [b' '; 30];
        for (d, &s) in self.debug_name.iter_mut().zip(name.as_bytes().iter()) {
            *d = s;
        }
        self.debug_subs = subs;
        self.debug_contents.clear();
        self.debug_contents.extend_from_slice(contents);
    }

    /// Writes the formatted `DEBUG-ITEM` record directly into `dst` (zero heap allocation),
    /// space-padding any trailing bytes beyond `56 + debug_contents.len()`.
    ///
    /// # Arguments
    ///
    /// * `dst` - Destination `DEBUG-ITEM` record slice (typically `>= 57` bytes).
    pub fn write_into_buffer(&self, dst: &mut [u8]) {
        dst.fill(b' ');
        let mut header = [b' '; DEBUG_ITEM_HEADER_LEN];
        for (d, &s) in header.iter_mut().zip(self.debug_line.iter()) {
            *d = s;
        }
        for (d, &s) in header.iter_mut().skip(7).zip(self.debug_name.iter()) {
            *d = s;
        }
        for (idx, sub_opt) in self.debug_subs.into_iter().enumerate() {
            let formatted = format_debug_sub(sub_opt);
            let offset = 38_usize.saturating_add(idx.saturating_mul(6));
            for (d, &s) in header.iter_mut().skip(offset).zip(formatted.iter()) {
                *d = s;
            }
        }
        for (d, &s) in dst.iter_mut().zip(header.iter()) {
            *d = s;
        }
        for (d, &s) in dst
            .iter_mut()
            .skip(DEBUG_ITEM_HEADER_LEN)
            .zip(self.debug_contents.iter())
        {
            *d = s;
        }
    }

    /// Materializes `DEBUG-ITEM` into a flat record of `56 + content_width` bytes.
    ///
    /// # Arguments
    ///
    /// * `content_width` - Declared byte width of `DEBUG-CONTENTS` (`>= 1` in `DEBUG-ITEM`).
    #[must_use]
    pub fn to_record_bytes(&self, content_width: usize) -> Vec<u8> {
        let mut buf = vec![b' '; DEBUG_ITEM_HEADER_LEN.saturating_add(content_width)];
        self.write_into_buffer(&mut buf);
        buf
    }
}

/// Formats one `DEBUG-SUB-n` (`PIC S9999 SIGN IS LEADING SEPARATE`, 5 bytes or spaces when `None`).
///
/// # Arguments
///
/// * `sub_opt` - Optional signed subscript (`-9999..=9999`).
#[must_use]
pub(super) fn format_debug_sub(sub_opt: Option<i16>) -> [u8; 5] {
    let Some(val) = sub_opt else {
        return [b' '; 5];
    };
    let sign = if val < 0 { b'-' } else { b'+' };
    let mag = val.unsigned_abs().min(9999);
    [
        sign,
        b'0' + u8::try_from((mag / 1000) % 10).unwrap_or(0),
        b'0' + u8::try_from((mag / 100) % 10).unwrap_or(0),
        b'0' + u8::try_from((mag / 10) % 10).unwrap_or(0),
        b'0' + u8::try_from(mag % 10).unwrap_or(0),
    ]
}

/// Trigger origin for a `USE FOR DEBUGGING` declarative invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebugTriggerKind {
    /// Initial entry to the first procedure of a program (`"START PROGRAM"`).
    StartProgram,
    /// Sequential fall-through into a monitored paragraph/section (`"FALL THROUGH"`).
    FallThrough,
    /// Out-of-line `PERFORM` entry (`"PERFORM LOOP"`).
    PerformLoop,
    /// Explicit `GO TO` / `ALTER` transfer (`" "` blank contents).
    GoToTransfer,
    /// Monitored data-item read/write reference (field value or `"<NULL>"`).
    DataReference,
    /// Monitored file connector `OPEN`/`CLOSE`/`READ`/`WRITE` operation.
    FileOperation,
}

impl DebugTriggerKind {
    /// Returns the static `DEBUG-CONTENTS` label for procedure-level triggers (`None` for data/file hooks).
    #[must_use]
    pub const fn static_contents_label(self) -> Option<&'static [u8]> {
        match self {
            Self::StartProgram => Some(b"START PROGRAM"),
            Self::FallThrough => Some(b"FALL THROUGH"),
            Self::PerformLoop => Some(b"PERFORM LOOP"),
            Self::GoToTransfer => Some(b""),
            Self::DataReference | Self::FileOperation => None,
        }
    }
}

/// Kind of execution event emitted under `READY TRACE` (`-ftrace` / `-ftraceall`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TraceItemKind {
    /// Module or alternate `ENTRY` point (`"Entry:"`).
    Entry,
    /// Subprogram exit (`"Exit:"`).
    Exit,
    /// `SECTION` header (`"Section:"`).
    Section,
    /// Paragraph header (`"Paragraph:"`).
    Paragraph,
    /// Executable COBOL verb under `-ftraceall` (`""`).
    Statement,
}

impl TraceItemKind {
    /// Returns the 11-character right-aligned prefix column used by `GnuCOBOL` trace output.
    #[must_use]
    pub const fn prefix_col_12(self) -> &'static str {
        match self {
            Self::Entry => "     Entry:",
            Self::Exit => "      Exit:",
            Self::Section => "   Section:",
            Self::Paragraph => " Paragraph:",
            Self::Statement => "           ",
        }
    }
}

impl Default for RuntimeTraceTracker {
    /// Creates an inactive [`RuntimeTraceTracker`].
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeTraceTracker {
    /// Creates a new inactive [`RuntimeTraceTracker`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: false,
            last_source: String::new(),
            last_module: String::new(),
            module_lines: std::collections::BTreeMap::new(),
        }
    }

    /// Resets `active` and clears cached `Source:` / `Program-Id:` headers.
    pub fn reset(&mut self) {
        self.active = false;
        self.last_source.clear();
        self.last_module.clear();
        self.module_lines.clear();
    }

    /// Enables runtime trace output (`READY TRACE` or `COB_SET_TRACE=Y`).
    pub const fn ready_trace(&mut self) {
        self.active = true;
    }

    /// Disables runtime trace output (`RESET TRACE`).
    pub const fn reset_trace(&mut self) {
        self.active = false;
    }

    /// Returns whether trace output is currently enabled.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Formats a trace event if `self.active` is `true`, prepending `Source:` / `Program-Id:` headers on context change.
    ///
    /// When `line == 0` (used for `-ftrace` subprogram `Exit:` and fallthrough `Entry:` events where
    /// statement-level line tracking is inactive), reuses the module's last recorded procedure line.
    ///
    /// # Arguments
    ///
    /// * `source_file` - Source basename (e.g. `"caller.cob"`).
    /// * `module_id` - Active `PROGRAM-ID` (e.g. `"caller"`).
    /// * `kind` - [`TraceItemKind`] (`Entry`, `Exit`, `Section`, `Paragraph`, or `Statement`).
    /// * `item_name` - Procedure, entry, or statement verb name.
    /// * `line` - 1-based source line number (`0` to reuse the module's last recorded line).
    #[must_use]
    pub fn format_event(
        &mut self,
        source_file: &str,
        module_id: &str,
        kind: TraceItemKind,
        item_name: &str,
        line: u32,
    ) -> Option<String> {
        let eff_line = if line > 0 {
            let _ignored = self.module_lines.insert(String::from(module_id), line);
            line
        } else {
            self.module_lines.get(module_id).copied().unwrap_or(1)
        };
        if kind == TraceItemKind::Exit {
            let _ignored = self.module_lines.remove(module_id);
        }
        if !self.active {
            return None;
        }
        let mut out = String::with_capacity(96);
        if self.last_source != source_file {
            self.last_source.clear();
            self.last_source.push_str(source_file);
            self.last_module.clear();
            out.push_str("Source: '");
            out.push_str(source_file);
            out.push_str("'\n");
        }
        if self.last_module != module_id {
            self.last_module.clear();
            self.last_module.push_str(module_id);
            out.push_str("Program-Id:  ");
            out.push_str(module_id);
            out.push('\n');
        }
        let col12 = kind.prefix_col_12();
        let line_fmt =
            format!("Program-Id:  {module_id:<16}{col12} {item_name:<31} Line: {eff_line:>6}\n");
        out.push_str(&line_fmt);
        Some(out)
    }
}

/// Data section header category for `-fdump` runtime variable dumps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DumpSectionKind {
    /// `FILE` section.
    FileSection,
    /// `WORKING-STORAGE` section.
    WorkingStorage,
    /// `LOCAL-STORAGE` section.
    LocalStorage,
    /// `LINKAGE` section.
    Linkage,
}

impl DumpSectionKind {
    /// Returns the uppercase section banner printed in `-fdump` reports.
    #[must_use]
    pub const fn header_title(self) -> &'static str {
        match self {
            Self::FileSection => "FILE",
            Self::WorkingStorage => "WORKING-STORAGE",
            Self::LocalStorage => "LOCAL-STORAGE",
            Self::Linkage => "LINKAGE",
        }
    }

    /// Encodes `self` into a stable integer ABI code (`0..=3`).
    #[must_use]
    pub const fn to_abi_code(self) -> i64 {
        match self {
            Self::FileSection => 0,
            Self::WorkingStorage => 1,
            Self::LocalStorage => 2,
            Self::Linkage => 3,
        }
    }

    /// Decodes a `0..=3` ABI code into [`DumpSectionKind`].
    ///
    /// # Arguments
    ///
    /// * `code` - Numeric section code (`0..=3`).
    #[must_use]
    pub const fn from_abi_code(code: i64) -> Self {
        match code {
            0 => Self::FileSection,
            2 => Self::LocalStorage,
            3 => Self::Linkage,
            _ => Self::WorkingStorage,
        }
    }
}

/// Single formatted item row inside a `-fdump` section (supporting `<NULL> address` and `OCCURS` compression).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpItemRow {
    /// COBOL level number (`1..=49` or `77`).
    pub level: u8,
    /// Data-item name (e.g. `"A-TABLE"`, `"FLD-5-1"`).
    pub name: String,
    /// Optional 1-based subscript index when part of a single-dimensional `OCCURS` run.
    pub subscript: Option<u32>,
    /// Optional formatted value (`None` for non-null group headers, `Some("<NULL> address")` for unallocated `BASED`/`LINKAGE`).
    pub formatted_value: Option<String>,
}

/// Renders a `-fdump` section with `**********************` banner and `same as (...)` run-length compression.
///
/// # Arguments
///
/// * `section` - [`DumpSectionKind`] banner kind.
/// * `rows` - Ordered [`DumpItemRow`] slice.
#[must_use]
pub fn format_dump_section(section: DumpSectionKind, rows: &[DumpItemRow]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    out.push_str(section.header_title());
    out.push_str("\n**********************\n");
    let mut idx = 0_usize;
    while let Some(row) = rows.get(idx) {
        if let (Some(sub_start), Some(val)) = (row.subscript, row.formatted_value.as_deref()) {
            let mut run_end_idx = idx;
            let mut last_sub = sub_start;
            while let Some(next_row) = rows.get(run_end_idx + 1) {
                if next_row.level == row.level
                    && next_row.name == row.name
                    && next_row.subscript == Some(last_sub + 1)
                    && next_row.formatted_value.as_deref() == Some(val)
                {
                    run_end_idx += 1;
                    last_sub += 1;
                } else {
                    break;
                }
            }
            out.push_str(&format_single_dump_row(
                row.level,
                &row.name,
                Some(sub_start),
                Some(val),
            ));
            if last_sub == sub_start + 1 {
                out.push_str(&format_same_as_line(
                    row.level,
                    &row.name,
                    &format!("({last_sub})"),
                    sub_start,
                ));
            } else if last_sub > sub_start + 1 {
                out.push_str(&format_same_as_line(
                    row.level,
                    &row.name,
                    &format!("({}..{last_sub})", sub_start + 1),
                    sub_start,
                ));
            }
            idx = run_end_idx + 1;
        } else {
            out.push_str(&format_single_dump_row(
                row.level,
                &row.name,
                row.subscript,
                row.formatted_value.as_deref(),
            ));
            idx += 1;
        }
    }
    out
}

/// Formats one indented `-fdump` item line (`"01        NAME.                          <NULL> address\n"` or `"  05      FLD                           'abc'\n"`).
///
/// # Arguments
///
/// * `level` - COBOL hierarchy level (`1..=49` or `77`).
/// * `name` - Data-item name.
/// * `sub` - Optional 1-based `OCCURS` subscript.
/// * `val_opt` - Optional formatted display value (`None` for group headers, `Some("<ABORTED>")` on unmapped memory).
#[must_use]
pub(super) fn format_single_dump_row(
    level: u8,
    name: &str,
    sub: Option<u32>,
    val_opt: Option<&str>,
) -> String {
    let indent = dump_level_indent(level);
    let lvl_col = format!("{indent}{level:02}");
    let sub_suffix = sub.map_or_else(String::new, |s| format!(" ({s})"));
    match val_opt {
        None => format!("{lvl_col:<10}{name}{sub_suffix}.\n"),
        Some("<NULL> address") => {
            let lhs = format!("{lvl_col:<10}{name}{sub_suffix}.");
            if lhs.len() < 41 {
                format!("{lhs:<41}<NULL> address\n")
            } else {
                format!("{lhs} <NULL> address\n")
            }
        }
        Some("<ABORTED>") => {
            let lhs = format!("{lvl_col:<10}{name}{sub_suffix}");
            format!("{lhs:<41}\n >>>> Dump of {name} aborted! <<<< !!\n**********************\n")
        }
        Some(v) => {
            let lhs = format!("{lvl_col:<10}{name}{sub_suffix}");
            if lhs.len() < 41 {
                format!("{lhs:<41}{v}\n")
            } else {
                format!("{lhs} {v}\n")
            }
        }
    }
}

/// Formats a compressed `"same as (k)"` line for consecutive identical `OCCURS` occurrences.
///
/// # Arguments
///
/// * `level` - COBOL hierarchy level.
/// * `name` - Data-item name.
/// * `range_label` - Parenthesized subscript or range label (`"(2)"` or `"(2..5)"`).
/// * `ref_sub` - Reference 1-based subscript `k`.
#[must_use]
pub(super) fn format_same_as_line(
    level: u8,
    name: &str,
    range_label: &str,
    ref_sub: u32,
) -> String {
    let indent = dump_level_indent(level);
    let lvl_col = format!("{indent}{level:02}");
    format!("{lvl_col:<10}{name} {range_label} same as ({ref_sub})\n")
}

/// Computes leading indentation spaces for a COBOL level number in `-fdump`.
///
/// # Arguments
///
/// * `level` - COBOL hierarchy level (`1..=49` or `77`).
#[must_use]
pub(super) const fn dump_level_indent(level: u8) -> &'static str {
    if level == 1 || level == 77 {
        ""
    } else if level == 2 {
        " "
    } else if level <= 5 {
        "  "
    } else if level <= 10 {
        "     "
    } else {
        "       "
    }
}

/// Output routing target resolved from `COB_DUMP_FILE` on abnormal runtime termination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DumpDestination {
    /// `COB_DUMP_FILE=NONE` disables module variable dump output.
    Disabled,
    /// Empty or unset `COB_DUMP_FILE` writes module dump output directly to `stderr`.
    Stderr,
    /// Non-empty `COB_DUMP_FILE` path writes dump report to file and logs `"dump written to <path>"` on `stderr`.
    File(String),
}

/// Resolves `COB_DUMP_FILE` environment variable text into a [`DumpDestination`].
///
/// # Arguments
///
/// * `cob_dump_file` - Optional `COB_DUMP_FILE` value.
#[must_use]
pub fn resolve_dump_destination(cob_dump_file: Option<&str>) -> DumpDestination {
    let Some(raw) = cob_dump_file.map(str::trim) else {
        return DumpDestination::Stderr;
    };
    if raw.is_empty() {
        DumpDestination::Stderr
    } else if raw.eq_ignore_ascii_case("NONE") {
        DumpDestination::Disabled
    } else {
        DumpDestination::File(String::from(raw))
    }
}

/// Formats printable ASCII `bytes` in quoted 56-character `-fdump` continuation lines.
///
/// # Arguments
///
/// * `bytes` - Printable ASCII slice (`0x20..=0x7E`).
#[must_use]
pub(super) fn format_quoted_dump_chunks(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let end = (offset + 56).min(bytes.len());
        let chunk = bytes.get(offset..end).unwrap_or(&[]);
        if offset == 0 {
            out.push('\'');
        } else {
            let pos1 = offset + 1;
            let _ignored = write!(out, "\n{pos1:>40}:'");
        }
        for &b in chunk {
            out.push(char::from(b));
        }
        out.push('\'');
        offset = end;
    }
    out
}

/// Formats raw alphanumeric/numeric bytes into `GnuCOBOL` `-fdump` display notation
/// (`ALL SPACES`, `ALL ZEROES`, `ALL LOW-VALUES`, `ALL HIGH-VALUES`, `'text'`, or `0x...` hex).
///
/// # Arguments
///
/// * `bytes` - Raw storage slice.
#[must_use]
pub fn format_dump_raw_bytes(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    if bytes.is_empty() {
        return String::from("''");
    }
    if bytes.len() > 1 && bytes.iter().all(|&b| b == b' ') {
        return String::from("ALL SPACES");
    }
    if bytes.len() > 1 && bytes.iter().all(|&b| b == b'0') {
        return String::from("ALL ZEROES");
    }
    if bytes.iter().all(|&b| b == 0) {
        return if bytes.len() > 1 {
            String::from("ALL LOW-VALUES")
        } else {
            String::from("LOW-VALUE")
        };
    }
    if bytes.iter().all(|&b| b == 0xFF) {
        return if bytes.len() > 1 {
            String::from("ALL HIGH-VALUES")
        } else {
            String::from("HIGH-VALUE")
        };
    }
    if bytes.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
        return format_quoted_dump_chunks(bytes);
    }
    let non_nul_len = bytes.iter().rposition(|&b| b != 0).map_or(0, |idx| idx + 1);
    if bytes.len() - non_nul_len >= 2 {
        let prefix = bytes.get(..non_nul_len).unwrap_or(&[]);
        if prefix.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
            let mut out = format_quoted_dump_chunks(prefix);
            out.push_str("\n                                  trailing LOW-VALUES");
            return out;
        }
    }
    let mut hex = String::with_capacity(2 + bytes.len() * 2);
    hex.push_str("0x");
    for &b in bytes {
        let _ignored = write!(hex, "{b:02x}");
    }
    hex
}
