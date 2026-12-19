//! Arena-managed linear-memory `passglass_*` WebAssembly C-ABI and JSON protocol handlers
//! (`passglass_abi_version`, `passglass_alloc`, `passglass_free`, `passglass_compile_json`,
//! `passglass_run_json`, `passglass_debug_json`, `passglass_result_ptr`, `passglass_result_len`).
//!
//! All buffer management, JSON parsing, compiler invocation, and debugger session tables live
//! inside `safe_arena` under `#![forbid(unsafe_code)]`, with zero `unsafe` blocks or raw pointer
//! dereferences anywhere in `coblang-wasm`.

#![deny(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Pure-safe (`#![forbid(unsafe_code)]`) arena state, JSON protocol parser, and response encoders.
mod safe_arena {
    #![forbid(unsafe_code)]

    use std::borrow::Cow;
    use std::collections::BTreeMap;
    use std::fmt::Write as _;
    use std::sync::{Mutex, OnceLock};

    use coblang_common::{
        CoblangError, Dialect, LineNumber, OptimizationLevel, PointerByteWidth, Result,
        SourceFormat,
    };
    use coblang_xml_json::{JsonValue, parse_json_document};

    use crate::hir_debugger::{
        Breakpoint, DEFAULT_MAX_DEBUG_STEPS, DebugAction, DebuggerSnapshot, HirDebugSession,
        PerformStackFrame, WatchVariable, compile_cobol_showcase, run_hir_program_to_completion,
    };
    use crate::ir_showcase::{IrLineRange, LineCorrelation, ShowcaseAsmTarget, X86AsmSyntax};
    use crate::playground_sdk::{
        FrontendCompileOptions, StructuredDiagnostic, coblang_wasm_check_source_with_options,
        coblang_wasm_lower_hir_with_options, escape_json_str,
    };

    /// Current `passglass_*` WebAssembly protocol version (`1`).
    pub(super) const ABI_VERSION: u32 = 1;

    /// Synchronized arena owning linear-memory input buffers, active debugger sessions, and the last JSON result.
    #[derive(Default)]
    struct PassglassArena {
        /// Allocated linear-memory input buffers keyed by `buf.as_ptr().addr()`.
        buffers: BTreeMap<usize, Vec<u8>>,
        /// Active stateful COBOL HIR debugger sessions keyed by numeric `sessionId`.
        sessions: BTreeMap<u64, HirDebugSession>,
        /// Next monotonic `sessionId` counter (`1..`).
        next_session_id: u64,
        /// Latest serialized UTF-8 JSON response buffer read via `passglass_result_ptr` / `passglass_result_len`.
        last_result: Vec<u8>,
    }

    /// Returns the singleton [`PassglassArena`] mutex.
    fn arena_slot() -> &'static Mutex<PassglassArena> {
        /// Process/guest-wide arena table singleton.
        static ARENA: OnceLock<Mutex<PassglassArena>> = OnceLock::new();
        ARENA.get_or_init(|| Mutex::new(PassglassArena::default()))
    }

    /// Runs `op` with exclusive access to [`PassglassArena`], recovering cleanly on poisoned locks.
    ///
    /// # Arguments
    ///
    /// * `op` - Closure receiving `&mut PassglassArena`.
    fn with_arena<R>(op: impl FnOnce(&mut PassglassArena) -> R) -> R {
        let mut guard = arena_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        op(&mut guard)
    }

    /// Allocates an arena-owned `Vec<u8>` buffer of `byte_len` bytes (`>= 1` internally) and returns its
    /// exact linear-memory address (`buf.as_ptr().addr()`).
    ///
    /// # Arguments
    ///
    /// * `byte_len` - Requested capacity in bytes.
    pub(super) fn alloc_buffer(byte_len: usize) -> usize {
        with_arena(|arena| {
            let buf = vec![0_u8; byte_len.max(1)];
            let addr = buf.as_ptr().addr();
            arena.buffers.insert(addr, buf);
            addr
        })
    }

    /// Releases a previously allocated buffer identified by `ptr`.
    ///
    /// # Arguments
    ///
    /// * `ptr` - Linear-memory address returned by [`alloc_buffer`].
    pub(super) fn free_buffer(ptr: usize) {
        with_arena(|arena| {
            let _removed = arena.buffers.remove(&ptr);
        });
    }

    /// Copies `payload` safely into the arena buffer registered at `ptr`, returning `true` on fit.
    ///
    /// # Arguments
    ///
    /// * `ptr` - Linear-memory handle returned by [`alloc_buffer`].
    /// * `payload` - Input bytes to store at offset `0`.
    pub(super) fn write_buffer_bytes(ptr: usize, payload: &[u8]) -> bool {
        with_arena(|arena| {
            let Some(buf) = arena.buffers.get_mut(&ptr) else {
                return false;
            };
            let Some(dst) = buf.get_mut(..payload.len()) else {
                return false;
            };
            dst.copy_from_slice(payload);
            true
        })
    }

    /// Clears all allocated buffers, active debug sessions, and cached result bytes.
    pub(super) fn reset_all_state() {
        with_arena(|arena| {
            arena.buffers.clear();
            arena.sessions.clear();
            arena.next_session_id = 0;
            arena.last_result.clear();
        });
    }

    /// Returns the linear-memory byte address of `last_result`.
    pub(super) fn result_ptr() -> usize {
        with_arena(|arena| arena.last_result.as_ptr().addr())
    }

    /// Returns the byte length of `last_result`.
    pub(super) fn result_len() -> usize {
        with_arena(|arena| arena.last_result.len())
    }

    /// Returns a UTF-8 copy of `last_result`.
    pub(super) fn read_result_utf8() -> String {
        with_arena(|arena| String::from_utf8_lossy(&arena.last_result).into_owned())
    }

    /// Extracts a UTF-8 request string from `(req_ptr, req_len)` inside `arena.buffers`.
    ///
    /// # Arguments
    ///
    /// * `endpoint` - Calling `passglass_*` symbol name for diagnostics.
    /// * `req_ptr` - Arena buffer address.
    /// * `req_len` - Active UTF-8 byte length.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::WasmShowcaseProtocol`] on unknown handle, out-of-range length, or invalid UTF-8.
    fn extract_request_utf8(
        endpoint: &'static str,
        req_ptr: usize,
        req_len: usize,
    ) -> Result<String> {
        with_arena(|arena| {
            let buf =
                arena
                    .buffers
                    .get(&req_ptr)
                    .ok_or_else(|| CoblangError::WasmShowcaseProtocol {
                        endpoint,
                        message: format!("unallocated or freed buffer handle {req_ptr:#x}"),
                    })?;
            let slice = buf
                .get(..req_len)
                .ok_or_else(|| CoblangError::WasmShowcaseProtocol {
                    endpoint,
                    message: format!(
                        "request length {req_len} exceeds allocated capacity {}",
                        buf.len()
                    ),
                })?;
            std::str::from_utf8(slice)
                .map(String::from)
                .map_err(|_err| CoblangError::WasmShowcaseProtocol {
                    endpoint,
                    message: String::from("request payload is not valid UTF-8"),
                })
        })
    }

    /// Stores `json` into `arena.last_result` and returns `status_code`.
    ///
    /// # Arguments
    ///
    /// * `status_code` - C-ABI status (`0` = ok, `1` = error).
    /// * `json` - Serialized UTF-8 JSON document.
    fn finish_with_json(status_code: i32, json: String) -> i32 {
        with_arena(|arena| {
            arena.last_result = json.into_bytes();
        });
        status_code
    }

    /// Handles `passglass_compile_json(req_ptr, req_len)`.
    ///
    /// # Arguments
    ///
    /// * `req_ptr` - Arena buffer address.
    /// * `req_len` - Request UTF-8 byte length.
    pub(super) fn dispatch_compile_handle(req_ptr: usize, req_len: usize) -> i32 {
        match extract_request_utf8("passglass_compile_json", req_ptr, req_len) {
            Ok(text) => {
                let (code, json) = handle_compile_json_str(&text);
                finish_with_json(code, json)
            }
            Err(err) => finish_with_json(1, format_error_only_json(&err, &[])),
        }
    }

    /// Handles `passglass_run_json(req_ptr, req_len)`.
    ///
    /// # Arguments
    ///
    /// * `req_ptr` - Arena buffer address.
    /// * `req_len` - Request UTF-8 byte length.
    pub(super) fn dispatch_run_handle(req_ptr: usize, req_len: usize) -> i32 {
        match extract_request_utf8("passglass_run_json", req_ptr, req_len) {
            Ok(text) => {
                let (code, json) = handle_run_json_str(&text);
                finish_with_json(code, json)
            }
            Err(err) => finish_with_json(1, format_error_only_json(&err, &[])),
        }
    }

    /// Handles `passglass_debug_json(req_ptr, req_len)`.
    ///
    /// # Arguments
    ///
    /// * `req_ptr` - Arena buffer address.
    /// * `req_len` - Request UTF-8 byte length.
    pub(super) fn dispatch_debug_handle(req_ptr: usize, req_len: usize) -> i32 {
        match extract_request_utf8("passglass_debug_json", req_ptr, req_len) {
            Ok(text) => {
                let (code, json) = handle_debug_json_str(&text);
                finish_with_json(code, json)
            }
            Err(err) => finish_with_json(1, format_error_only_json(&err, &[])),
        }
    }

    // ========================================================================
    // JSON Request Parsing & Protocol Execution
    // ========================================================================

    /// Parsed common compiler configuration extracted from a JSON request object.
    struct ParsedCompileConfig {
        /// COBOL source text.
        source: String,
        /// Virtual filename (`"showcase.cob"` by default).
        filename: String,
        /// Frontend options (`Dialect`, `OptimizationLevel`, `SourceFormat`, `PointerByteWidth`).
        options: FrontendCompileOptions,
        /// Selected target assembly flavor.
        asm_target: ShowcaseAsmTarget,
        /// Optional step limit ceiling (`0` = default `1_000_000`).
        max_steps: u64,
    }

    /// Executes `passglass_compile_json` over a UTF-8 JSON string, returning `(status_code, response_json)`.
    ///
    /// # Arguments
    ///
    /// * `request_json` - Raw UTF-8 JSON request string.
    pub(super) fn handle_compile_json_str(request_json: &str) -> (i32, String) {
        let cfg = match parse_compile_config("passglass_compile_json", request_json) {
            Ok((parsed, _)) => parsed,
            Err(err) => return (1, format_error_only_json(&err, &[])),
        };
        match compile_cobol_showcase(&cfg.filename, &cfg.source, &cfg.options, cfg.asm_target) {
            Ok(out) => (0, format_compile_success_json(&out, cfg.options.format)),
            Err(err) => {
                let diags = coblang_wasm_check_source_with_options(
                    &cfg.filename,
                    &cfg.source,
                    &cfg.options,
                )
                .map_or_default(|rep| rep.diagnostics);
                (1, format_error_only_json(&err, &diags))
            }
        }
    }

    /// Executes `passglass_run_json` over a UTF-8 JSON string, returning `(status_code, response_json)`.
    ///
    /// # Arguments
    ///
    /// * `request_json` - Raw UTF-8 JSON request string.
    pub(super) fn handle_run_json_str(request_json: &str) -> (i32, String) {
        let cfg = match parse_compile_config("passglass_run_json", request_json) {
            Ok((parsed, _)) => parsed,
            Err(err) => return (1, format_error_only_json(&err, &[])),
        };
        let unit =
            match coblang_wasm_lower_hir_with_options(&cfg.filename, &cfg.source, &cfg.options) {
                Ok(u) => u,
                Err(err) => {
                    let diags = coblang_wasm_check_source_with_options(
                        &cfg.filename,
                        &cfg.source,
                        &cfg.options,
                    )
                    .map_or_default(|rep| rep.diagnostics);
                    return (1, format_error_only_json(&err, &diags));
                }
            };
        match run_hir_program_to_completion(&unit, cfg.max_steps) {
            Ok(rep) => {
                let mut out = String::with_capacity(512);
                let _ignored = write!(
                    out,
                    "{{\"ok\":true,\"returnCode\":{},\"executedSteps\":{},\"stdout\":\"{}\",\"stderr\":\"{}\",\"watches\":",
                    rep.return_code,
                    rep.executed_steps,
                    escape_json_str(&rep.stdout),
                    escape_json_str(&rep.stderr),
                );
                append_watches_json(&mut out, &rep.watches);
                out.push_str(",\"diagnostics\":");
                append_diagnostics_json(&mut out, &unit.diagnostics);
                out.push_str(",\"error\":null}");
                (0, out)
            }
            Err(err) => (1, format_error_only_json(&err, &unit.diagnostics)),
        }
    }

    /// Executes `passglass_debug_json` over a UTF-8 JSON string, returning `(status_code, response_json)`.
    ///
    /// # Arguments
    ///
    /// * `request_json` - Raw UTF-8 JSON request string.
    pub(super) fn handle_debug_json_str(request_json: &str) -> (i32, String) {
        let doc = match parse_json_document(request_json) {
            Ok(v) => v,
            Err(err) => return (1, format_error_only_json(&err, &[])),
        };
        let Some(fields) = as_json_object(&doc) else {
            let err = CoblangError::WasmShowcaseProtocol {
                endpoint: "passglass_debug_json",
                message: String::from("expected top-level JSON object"),
            };
            return (1, format_error_only_json(&err, &[]));
        };

        let Some(action_raw) = get_str_field(fields, &["action", "command"]) else {
            let err = CoblangError::WasmShowcaseProtocol {
                endpoint: "passglass_debug_json",
                message: String::from("missing required string field `action`"),
            };
            return (1, format_error_only_json(&err, &[]));
        };
        let norm_action = action_raw.trim().to_ascii_lowercase();
        let req_session_id = get_u64_field(fields, &["sessionId", "session_id"]);

        if norm_action == "start" && get_str_field(fields, &["source", "code"]).is_some() {
            return start_new_debug_session_json(request_json, fields, req_session_id);
        }
        if norm_action == "close" {
            let Some(sid) = req_session_id else {
                let err = CoblangError::HirDebuggerInvalidSession {
                    session_id: 0,
                    reason: String::from("`close` action requires numeric `sessionId`"),
                };
                return (1, format_error_only_json(&err, &[]));
            };
            let removed = with_arena(|arena| arena.sessions.remove(&sid).is_some());
            return if removed {
                (
                    0,
                    format!(
                        "{{\"ok\":true,\"sessionId\":{sid},\"stopReason\":\"closed\",\"error\":null}}"
                    ),
                )
            } else {
                let err = CoblangError::HirDebuggerInvalidSession {
                    session_id: sid,
                    reason: String::from("unknown debugger session handle"),
                };
                (1, format_error_only_json(&err, &[]))
            };
        }

        let Some(sid) = req_session_id else {
            let err = CoblangError::HirDebuggerInvalidSession {
                session_id: 0,
                reason: format!(
                    "action `{action_raw}` requires `sessionId` (or `source` on `start`)"
                ),
            };
            return (1, format_error_only_json(&err, &[]));
        };

        let result = with_arena(|arena| -> Result<DebuggerSnapshot> {
            let session = arena.sessions.get_mut(&sid).ok_or_else(|| {
                CoblangError::HirDebuggerInvalidSession {
                    session_id: sid,
                    reason: String::from("debugger session not found"),
                }
            })?;
            let action = parse_step_action(&norm_action, fields, session)?;
            session.apply(action)
        });

        match result {
            Ok(snap) => (0, format_debug_snapshot_json(&snap, &[])),
            Err(err) => (1, format_error_only_json(&err, &[])),
        }
    }

    /// Compiles and registers a fresh [`HirDebugSession`] for `"action": "start"` with `"source"`.
    ///
    /// # Arguments
    ///
    /// * `request_json` - Full request JSON string.
    /// * `fields` - Parsed top-level JSON object members.
    /// * `explicit_sid` - Optional caller-supplied `sessionId` override.
    fn start_new_debug_session_json(
        request_json: &str,
        fields: &[(String, JsonValue)],
        explicit_sid: Option<u64>,
    ) -> (i32, String) {
        let cfg = match parse_compile_config("passglass_debug_json", request_json) {
            Ok((parsed, _)) => parsed,
            Err(err) => return (1, format_error_only_json(&err, &[])),
        };
        let sid = explicit_sid.unwrap_or_else(|| {
            with_arena(|arena| {
                arena.next_session_id = arena.next_session_id.saturating_add(1);
                arena.next_session_id
            })
        });
        let unit =
            match coblang_wasm_lower_hir_with_options(&cfg.filename, &cfg.source, &cfg.options) {
                Ok(u) => u,
                Err(err) => {
                    let diags = coblang_wasm_check_source_with_options(
                        &cfg.filename,
                        &cfg.source,
                        &cfg.options,
                    )
                    .map_or_default(|rep| rep.diagnostics);
                    return (1, format_error_only_json(&err, &diags));
                }
            };
        let correlations = crate::ir_showcase::compile_hir_showcase(&unit, cfg.asm_target, &[], 0)
            .map_or_default(|sc| sc.line_correlations);

        let mut session =
            match HirDebugSession::from_lowered_unit(sid, &unit, correlations, cfg.max_steps) {
                Ok(s) => s,
                Err(err) => return (1, format_error_only_json(&err, &unit.diagnostics)),
            };
        let bps = collect_breakpoints_from_json(fields, &session);
        if !bps.is_empty() {
            session.set_breakpoints(bps);
        }
        let snap = session.reset_to_entry();
        with_arena(|arena| {
            arena.sessions.insert(sid, session);
        });
        (0, format_debug_snapshot_json(&snap, &unit.diagnostics))
    }

    /// Maps a normalized action string into a [`DebugAction`].
    ///
    /// # Arguments
    ///
    /// * `norm_action` - Lowercase trimmed action name.
    /// * `fields` - Request JSON object properties.
    /// * `session` - Target [`HirDebugSession`] resolving paragraph names.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::WasmShowcaseProtocol`] when `norm_action` is unrecognized.
    fn parse_step_action(
        norm_action: &str,
        fields: &[(String, JsonValue)],
        session: &HirDebugSession,
    ) -> Result<DebugAction> {
        match norm_action {
            "start" | "reset" => Ok(DebugAction::Start),
            "continue" | "resume" => Ok(DebugAction::Continue),
            "stepinto" | "step_into" | "step" => Ok(DebugAction::StepInto),
            "stepover" | "step_over" | "next" => Ok(DebugAction::StepOver),
            "stepout" | "step_out" | "finish" => Ok(DebugAction::StepOut),
            "stepback" | "step_back" | "reverse_step" => Ok(DebugAction::StepBack),
            "syncbreakpoints" | "sync_breakpoints" => Ok(DebugAction::SyncBreakpoints(
                collect_breakpoints_from_json(fields, session),
            )),
            other => Err(CoblangError::WasmShowcaseProtocol {
                endpoint: "passglass_debug_json",
                message: format!("unknown debugger action `{other}`"),
            }),
        }
    }

    /// Extracts `lineBreakpoints` and `paragraphBreakpoints` arrays from `fields`.
    ///
    /// # Arguments
    ///
    /// * `fields` - Request JSON object properties.
    /// * `session` - [`HirDebugSession`] resolving paragraph symbols.
    fn collect_breakpoints_from_json(
        fields: &[(String, JsonValue)],
        session: &HirDebugSession,
    ) -> Vec<Breakpoint> {
        let mut out = Vec::new();
        if let Some(JsonValue::Array(items)) =
            get_field(fields, &["lineBreakpoints", "line_breakpoints"])
        {
            for item in items {
                if let JsonValue::Number(num_s) = item
                    && let Ok(raw_ln) = num_s.parse::<u32>()
                    && let Ok(ln) = LineNumber::try_from_one_based(raw_ln)
                {
                    out.push(Breakpoint::Line(ln));
                }
            }
        }
        if let Some(JsonValue::Array(items)) =
            get_field(fields, &["paragraphBreakpoints", "paragraph_breakpoints"])
        {
            for item in items {
                if let JsonValue::Str(pname) = item
                    && let Some(bp) = session.resolve_paragraph_breakpoint(pname)
                {
                    out.push(bp);
                }
            }
        }
        out
    }

    /// Parses common compiler options (`source`, `filename`, `dialect`, `optLevel`, `sourceFormat`, `asmTarget`, `maxSteps`).
    ///
    /// # Arguments
    ///
    /// * `endpoint` - Calling `passglass_*` endpoint name.
    /// * `request_json` - Raw UTF-8 JSON document.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] on malformed JSON, non-object root, missing `source`, or invalid option values.
    fn parse_compile_config(
        endpoint: &'static str,
        request_json: &str,
    ) -> Result<(ParsedCompileConfig, Vec<(String, JsonValue)>)> {
        let doc = parse_json_document(request_json)?;
        let Some(fields) = as_json_object(&doc) else {
            return Err(CoblangError::WasmShowcaseProtocol {
                endpoint,
                message: String::from("expected top-level JSON object"),
            });
        };

        let Some(raw_src) = get_str_field(fields, &["source", "code"]) else {
            return Err(CoblangError::WasmShowcaseProtocol {
                endpoint,
                message: String::from("missing required string field `source`"),
            });
        };
        let source = String::from(raw_src);
        let filename = get_str_field(fields, &["filename", "file"])
            .unwrap_or("showcase.cob")
            .to_owned();

        let dialect = match get_str_field(fields, &["dialect", "standard", "std"]) {
            Some(raw_d) => parse_dialect_flexible(endpoint, raw_d)?,
            None => Dialect::Cobol2023,
        };
        let opt_level = match get_str_field(fields, &["optLevel", "opt_level", "opt"]) {
            Some(raw_o) => parse_opt_level_flexible(endpoint, raw_o)?,
            None => OptimizationLevel::O2,
        };
        let format = match get_str_field(fields, &["sourceFormat", "source_format", "format"]) {
            Some(raw_f) => parse_source_format_flexible(endpoint, raw_f)?,
            None => SourceFormat::Auto,
        };

        let mut asm_target = match get_str_field(fields, &["asmTarget", "asm_target", "target"]) {
            Some(raw_t) => ShowcaseAsmTarget::parse_token(raw_t)?,
            None => ShowcaseAsmTarget::Wasm32Wat,
        };
        if let ShowcaseAsmTarget::X86_64(_) = asm_target
            && let Some(syn_s) = get_str_field(fields, &["x86Syntax", "x86_syntax"])
        {
            asm_target = match syn_s.trim().to_ascii_lowercase().as_str() {
                "att" | "at&t" => ShowcaseAsmTarget::X86_64(X86AsmSyntax::Att),
                "intel" => ShowcaseAsmTarget::X86_64(X86AsmSyntax::Intel),
                other => {
                    return Err(CoblangError::WasmShowcaseProtocol {
                        endpoint,
                        message: format!("unsupported x86Syntax `{other}`"),
                    });
                }
            };
        }

        let ptr_width = match asm_target {
            ShowcaseAsmTarget::Wasm32Wat => PointerByteWidth::Bytes4,
            ShowcaseAsmTarget::X86_64(_) | ShowcaseAsmTarget::Aarch64 => PointerByteWidth::Bytes8,
        };
        let max_steps =
            get_u64_field(fields, &["maxSteps", "max_steps"]).unwrap_or(DEFAULT_MAX_DEBUG_STEPS);

        Ok((
            ParsedCompileConfig {
                source,
                filename,
                options: FrontendCompileOptions::new(dialect, opt_level, format, ptr_width),
                asm_target,
                max_steps,
            },
            fields.to_vec(),
        ))
    }

    /// Parses any of the 17 COBOL [`Dialect`] identifiers (case-insensitive, hyphen/space tolerant).
    ///
    /// # Arguments
    ///
    /// * `endpoint` - Endpoint label for error diagnostics.
    /// * `raw` - Raw dialect string from JSON.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::WasmShowcaseProtocol`] when `raw` does not match any supported dialect.
    fn parse_dialect_flexible(endpoint: &'static str, raw: &str) -> Result<Dialect> {
        let lower = raw.trim().to_ascii_lowercase().replace([' ', '_'], "-");
        let mapped = match lower.as_str() {
            "microfocus" | "micro-focus" => "mf",
            "gnucobol" => "gnu",
            "x-open" => "xopen",
            other => other,
        };
        Dialect::from_cli_name(mapped).map_err(|_err| CoblangError::WasmShowcaseProtocol {
            endpoint,
            message: format!("unsupported COBOL dialect `{raw}`"),
        })
    }

    /// Parses an [`OptimizationLevel`] token (`"-O0"`, `"O2"`, `"3"`, `"-Oz"`, etc.).
    ///
    /// # Arguments
    ///
    /// * `endpoint` - Endpoint label for error diagnostics.
    /// * `raw` - Raw optimization string from JSON.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::WasmShowcaseProtocol`] if `raw` is invalid.
    fn parse_opt_level_flexible(endpoint: &'static str, raw: &str) -> Result<OptimizationLevel> {
        let trimmed = raw.trim();
        let normalized = match trimmed {
            "0" | "O0" | "o0" => "-O0",
            "1" | "O1" | "o1" | "O" => "-O1",
            "2" | "O2" | "o2" => "-O2",
            "3" | "O3" | "o3" => "-O3",
            "s" | "Os" | "os" => "-Os",
            "z" | "Oz" | "oz" => "-Oz",
            other => other,
        };
        OptimizationLevel::parse_flag(normalized, 1).map_err(|_err| {
            CoblangError::WasmShowcaseProtocol {
                endpoint,
                message: format!("unsupported optimization level `{raw}`"),
            }
        })
    }

    /// Parses a [`SourceFormat`] token (`"auto"`, `"fixed"`, `"free"`).
    ///
    /// # Arguments
    ///
    /// * `endpoint` - Endpoint label for error diagnostics.
    /// * `raw` - Raw source format string.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::WasmShowcaseProtocol`] if `raw` is unrecognized.
    fn parse_source_format_flexible(endpoint: &'static str, raw: &str) -> Result<SourceFormat> {
        let lower = raw.trim().to_ascii_lowercase();
        SourceFormat::parse_token(&lower, 1).map_err(|_err| CoblangError::WasmShowcaseProtocol {
            endpoint,
            message: format!(
                "unsupported sourceFormat `{raw}` (expected `auto`, `fixed`, or `free`)"
            ),
        })
    }

    // ========================================================================
    // JSON Object Accessors & Response Serializers
    // ========================================================================

    /// Extracts member slice if `val` is a [`JsonValue::Object`].
    ///
    /// # Arguments
    ///
    /// * `val` - Parsed [`JsonValue`].
    const fn as_json_object(val: &JsonValue) -> Option<&[(String, JsonValue)]> {
        match val {
            JsonValue::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    /// Looks up the first matching key from `keys` inside `fields`.
    ///
    /// # Arguments
    ///
    /// * `fields` - JSON object entries.
    /// * `keys` - Candidate property names in priority order.
    fn get_field<'a>(fields: &'a [(String, JsonValue)], keys: &[&str]) -> Option<&'a JsonValue> {
        for &want in keys {
            for (k, v) in fields {
                if k == want {
                    return Some(v);
                }
            }
        }
        None
    }

    /// Looks up a string property by candidate `keys`.
    ///
    /// # Arguments
    ///
    /// * `fields` - JSON object entries.
    /// * `keys` - Candidate property names.
    fn get_str_field<'a>(fields: &'a [(String, JsonValue)], keys: &[&str]) -> Option<&'a str> {
        match get_field(fields, keys)? {
            JsonValue::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Looks up an unsigned 64-bit integer property by candidate `keys`.
    ///
    /// # Arguments
    ///
    /// * `fields` - JSON object entries.
    /// * `keys` - Candidate property names.
    fn get_u64_field(fields: &[(String, JsonValue)], keys: &[&str]) -> Option<u64> {
        match get_field(fields, keys)? {
            JsonValue::Number(n) => n.parse::<u64>().ok(),
            _ => None,
        }
    }

    /// Serializes a successful [`crate::ir_showcase::ShowcaseCompileOutput`] to UTF-8 JSON.
    ///
    /// # Arguments
    ///
    /// * `out` - Showcase compilation output.
    /// * `format` - Active [`SourceFormat`].
    fn format_compile_success_json(
        out: &crate::ir_showcase::ShowcaseCompileOutput,
        format: SourceFormat,
    ) -> String {
        let mut buf = String::with_capacity(
            out.mlir_text.len() + out.llvm_ir_text.len() + out.asm_text.len() + 1024,
        );
        let _ignored = write!(
            buf,
            "{{\"ok\":true,\"dialect\":\"{}\",\"dialectLabel\":\"{}\",\"optLevel\":\"{}\",\"sourceFormat\":\"{}\",\"asmTarget\":\"{}\",\"mlir\":\"{}\",\"llvmIr\":\"{}\",\"asm\":\"{}\",\"executableWasmBase64\":\"{}\",\"wasmBytes\":{},\"lineCorrelations\":",
            out.dialect.as_str(),
            escape_json_str(out.dialect.display_label()),
            out.opt_level.as_flag(),
            format.as_str(),
            out.asm_target.as_str(),
            escape_json_str(&out.mlir_text),
            escape_json_str(&out.llvm_ir_text),
            escape_json_str(&out.asm_text),
            out.executable_wasm_base64,
            out.wasm_summary.total_bytes,
        );
        append_correlations_json(&mut buf, &out.line_correlations);
        buf.push_str(",\"diagnostics\":");
        append_diagnostics_json(&mut buf, &out.diagnostics);
        buf.push_str(",\"error\":null}");
        buf
    }

    /// Serializes a [`DebuggerSnapshot`] into UTF-8 JSON.
    ///
    /// # Arguments
    ///
    /// * `snap` - Live [`DebuggerSnapshot`].
    /// * `diags` - Optional frontend warning diagnostics.
    fn format_debug_snapshot_json(
        snap: &DebuggerSnapshot,
        diags: &[StructuredDiagnostic],
    ) -> String {
        let mut buf = String::with_capacity(1024);
        let cur_ln: Cow<'static, str> = snap
            .current_line
            .map_or(Cow::Borrowed("null"), |l| Cow::Owned(l.get().to_string()));
        let cur_para: Cow<'static, str> = snap
            .current_paragraph
            .as_deref()
            .map_or(Cow::Borrowed("null"), |p| {
                Cow::Owned(format!("\"{}\"", escape_json_str(p)))
            });
        let _ignored = write!(
            buf,
            "{{\"ok\":true,\"sessionId\":{},\"stepCount\":{},\"statementSteps\":{},\"checkpointCount\":{},\"halted\":{},\"stopReason\":\"{}\",\"returnCode\":{},\"currentLine\":{cur_ln},\"currentParagraph\":{cur_para},\"activeCorrelation\":",
            snap.session_id,
            snap.step_count,
            snap.statement_steps,
            snap.checkpoint_count,
            snap.halted,
            snap.stop_reason.as_str(),
            snap.return_code,
        );
        if let Some(corr) = &snap.active_correlation {
            append_single_correlation_json(&mut buf, corr);
        } else {
            buf.push_str("null");
        }
        buf.push_str(",\"callStack\":");
        append_call_stack_json(&mut buf, &snap.call_stack);
        buf.push_str(",\"watches\":");
        append_watches_json(&mut buf, &snap.watches);
        let _ignored = write!(
            buf,
            ",\"stdout\":\"{}\",\"stderr\":\"{}\",\"diagnostics\":",
            escape_json_str(&snap.stdout),
            escape_json_str(&snap.stderr),
        );
        append_diagnostics_json(&mut buf, diags);
        buf.push_str(",\"error\":null}");
        buf
    }

    /// Serializes a failure response carrying structured `diagnostics` and `error` message text.
    ///
    /// # Arguments
    ///
    /// * `err` - Triggered [`CoblangError`].
    /// * `diags` - Structured diagnostic records (`[]` when protocol/runtime error).
    fn format_error_only_json(err: &CoblangError, diags: &[StructuredDiagnostic]) -> String {
        let mut buf = String::with_capacity(256);
        buf.push_str("{\"ok\":false,\"diagnostics\":");
        append_diagnostics_json(&mut buf, diags);
        let _ignored = write!(
            buf,
            ",\"error\":\"{}\"}}",
            escape_json_str(&err.to_string())
        );
        buf
    }

    /// Appends a JSON array of [`StructuredDiagnostic`] objects (`1-based line`, `column`, `endLine`, `endColumn`).
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination JSON buffer.
    /// * `diags` - Slice of diagnostics.
    fn append_diagnostics_json(buf: &mut String, diags: &[StructuredDiagnostic]) {
        buf.push('[');
        for (idx, d) in diags.iter().enumerate() {
            if idx > 0 {
                buf.push(',');
            }
            let _ignored = write!(
                buf,
                "{{\"file\":\"{}\",\"line\":{},\"column\":{},\"endLine\":{},\"endColumn\":{},\"severity\":\"{}\",\"code\":\"{}\",\"message\":\"{}\"}}",
                escape_json_str(&d.file),
                d.line.get(),
                d.column.get(),
                d.end_line.get(),
                d.end_column.get(),
                d.severity.as_str(),
                escape_json_str(&d.code),
                escape_json_str(&d.message),
            );
        }
        buf.push(']');
    }

    /// Appends a JSON array of [`LineCorrelation`] objects.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination JSON buffer.
    /// * `corrs` - Slice of line correlations.
    fn append_correlations_json(buf: &mut String, corrs: &[LineCorrelation]) {
        buf.push('[');
        for (idx, c) in corrs.iter().enumerate() {
            if idx > 0 {
                buf.push(',');
            }
            append_single_correlation_json(buf, c);
        }
        buf.push(']');
    }

    /// Appends one `{"sourceLine":N,"mlirRange":[s,e],"llvmRange":[s,e],"asmRange":[s,e]}` object.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination JSON buffer.
    /// * `corr` - Single [`LineCorrelation`].
    fn append_single_correlation_json(buf: &mut String, corr: &LineCorrelation) {
        let _ignored = write!(
            buf,
            "{{\"sourceLine\":{},\"mlirRange\":",
            corr.source_line.get()
        );
        append_range_opt_json(buf, corr.mlir_range);
        buf.push_str(",\"llvmRange\":");
        append_range_opt_json(buf, corr.llvm_range);
        buf.push_str(",\"asmRange\":");
        append_range_opt_json(buf, corr.asm_range);
        buf.push('}');
    }

    /// Appends `[start, end]` or `null` for an `Option<IrLineRange>`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination JSON buffer.
    /// * `range` - Optional 1-based inclusive line range.
    fn append_range_opt_json(buf: &mut String, range: Option<IrLineRange>) {
        if let Some(r) = range {
            let _ignored = write!(buf, "[{},{}]", r.start_line.get(), r.end_line.get());
        } else {
            buf.push_str("null");
        }
    }

    /// Appends a JSON array of [`PerformStackFrame`] entries.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination JSON buffer.
    /// * `frames` - Active `PERFORM` call stack frames.
    fn append_call_stack_json(buf: &mut String, frames: &[PerformStackFrame]) {
        buf.push('[');
        for (idx, f) in frames.iter().enumerate() {
            if idx > 0 {
                buf.push(',');
            }
            let _ignored = write!(
                buf,
                "{{\"paragraph\":\"{}\",\"thruParagraph\":\"{}\",\"callSiteLine\":{},\"targetLine\":{}}}",
                escape_json_str(&f.paragraph),
                escape_json_str(&f.thru_paragraph),
                f.call_site_line.get(),
                f.target_line.get(),
            );
        }
        buf.push(']');
    }

    /// Appends a JSON array of [`WatchVariable`] entries.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination JSON buffer.
    /// * `watches` - Live Data Division watch items.
    fn append_watches_json(buf: &mut String, watches: &[WatchVariable]) {
        buf.push('[');
        for (idx, w) in watches.iter().enumerate() {
            if idx > 0 {
                buf.push(',');
            }
            let num_json = w.numeric_value.as_deref().map_or_else(
                || String::from("null"),
                |n| format!("\"{}\"", escape_json_str(n)),
            );
            let _ignored = write!(
                buf,
                "{{\"name\":\"{}\",\"level\":{},\"depth\":{},\"section\":\"{}\",\"picAndUsage\":\"{}\",\"byteOffset\":{},\"byteSize\":{},\"displayValue\":\"{}\",\"numericValue\":{num_json},\"rawHex\":\"{}\"}}",
                escape_json_str(&w.name),
                w.level,
                w.depth,
                w.section,
                escape_json_str(&w.pic_and_usage),
                w.byte_offset,
                w.byte_size,
                escape_json_str(&w.display_value),
                escape_json_str(&w.raw_hex),
            );
        }
        buf.push(']');
    }
}

// ============================================================================
// Safe Rust Slice & Arena Wrappers (Zero `unsafe`)
// ============================================================================

/// Writes `payload` into an arena buffer allocated by [`passglass_alloc`], returning `true` on success.
///
/// # Arguments
///
/// * `ptr` - Arena buffer address returned by [`passglass_alloc`].
/// * `payload` - UTF-8 JSON bytes to copy into the allocated arena buffer.
#[must_use]
pub fn passglass_write_input(ptr: usize, payload: &[u8]) -> bool {
    safe_arena::write_buffer_bytes(ptr, payload)
}

/// Reads the most recent UTF-8 JSON response produced by `passglass_compile_json`,
/// `passglass_run_json`, or `passglass_debug_json`.
#[must_use]
pub fn passglass_read_result() -> String {
    safe_arena::read_result_utf8()
}

/// Resets all allocated `passglass_*` buffers, active debugger sessions, and cached responses.
pub fn passglass_reset_state() {
    safe_arena::reset_all_state();
}

/// Executes the `passglass_compile_json` pipeline directly on a Rust `&str`, returning `(status, json)`.
///
/// # Arguments
///
/// * `request_json` - UTF-8 JSON compile request.
#[must_use]
pub fn passglass_compile_json_str(request_json: &str) -> (i32, String) {
    safe_arena::handle_compile_json_str(request_json)
}

/// Executes the `passglass_run_json` pipeline directly on a Rust `&str`, returning `(status, json)`.
///
/// # Arguments
///
/// * `request_json` - UTF-8 JSON execution request.
#[must_use]
pub fn passglass_run_json_str(request_json: &str) -> (i32, String) {
    safe_arena::handle_run_json_str(request_json)
}

/// Executes the `passglass_debug_json` pipeline directly on a Rust `&str`, returning `(status, json)`.
///
/// # Arguments
///
/// * `request_json` - UTF-8 JSON step-debugger command request.
#[must_use]
pub fn passglass_debug_json_str(request_json: &str) -> (i32, String) {
    safe_arena::handle_debug_json_str(request_json)
}

// ============================================================================
// Audited WebAssembly Linear-Memory C-ABI Exports (Zero `unsafe` Blocks)
// ============================================================================

/// Returns the active `passglass_*` WebAssembly C-ABI protocol version (`1`).
#[expect(
    unsafe_code,
    reason = "Audited Rust 2024 #[unsafe(no_mangle)] WebAssembly C-ABI export; body is 100% safe."
)]
#[unsafe(no_mangle)]
pub const extern "C" fn passglass_abi_version() -> u32 {
    safe_arena::ABI_VERSION
}

/// Allocates `byte_len` bytes in the safe interior-mutable arena and returns its linear-memory address.
///
/// # Arguments
///
/// * `byte_len` - Number of bytes requested by the host.
#[expect(
    unsafe_code,
    reason = "Audited Rust 2024 #[unsafe(no_mangle)] WebAssembly C-ABI export; body is 100% safe."
)]
#[unsafe(no_mangle)]
pub extern "C" fn passglass_alloc(byte_len: usize) -> usize {
    safe_arena::alloc_buffer(byte_len)
}

/// Releases a linear-memory buffer previously allocated via [`passglass_alloc`].
///
/// # Arguments
///
/// * `ptr` - Linear-memory address returned by [`passglass_alloc`].
#[expect(
    unsafe_code,
    reason = "Audited Rust 2024 #[unsafe(no_mangle)] WebAssembly C-ABI export; body is 100% safe."
)]
#[unsafe(no_mangle)]
pub extern "C" fn passglass_free(ptr: usize) {
    safe_arena::free_buffer(ptr);
}

/// Compiles a UTF-8 JSON showcase request stored in `(req_ptr, req_len)` across 17 COBOL dialects.
///
/// Writes the JSON response (`mlir`, `llvmIr`, `asm`, `executableWasmBase64`, `lineCorrelations`,
/// `diagnostics`) into the result slot (`0` on success, `1` on diagnostic/protocol error).
///
/// # Arguments
///
/// * `req_ptr` - Linear-memory buffer address returned by [`passglass_alloc`].
/// * `req_len` - UTF-8 JSON byte length inside `req_ptr`.
#[expect(
    unsafe_code,
    reason = "Audited Rust 2024 #[unsafe(no_mangle)] WebAssembly C-ABI export; body is 100% safe."
)]
#[unsafe(no_mangle)]
pub extern "C" fn passglass_compile_json(req_ptr: usize, req_len: usize) -> i32 {
    safe_arena::dispatch_compile_handle(req_ptr, req_len)
}

/// Compiles and deterministically executes a UTF-8 JSON COBOL request stored in `(req_ptr, req_len)`,
/// writing `stdout`, `stderr`, `returnCode`, `executedSteps`, and live `watches` JSON into the result slot.
///
/// # Arguments
///
/// * `req_ptr` - Linear-memory buffer address returned by [`passglass_alloc`].
/// * `req_len` - UTF-8 JSON byte length inside `req_ptr`.
#[expect(
    unsafe_code,
    reason = "Audited Rust 2024 #[unsafe(no_mangle)] WebAssembly C-ABI export; body is 100% safe."
)]
#[unsafe(no_mangle)]
pub extern "C" fn passglass_run_json(req_ptr: usize, req_len: usize) -> i32 {
    safe_arena::dispatch_run_handle(req_ptr, req_len)
}

/// Executes a stateful step-debugger JSON command (`start`, `continue`, `stepInto`, `stepOver`,
/// `stepOut`, `stepBack`, `syncBreakpoints`, `close`) stored in `(req_ptr, req_len)`.
///
/// # Arguments
///
/// * `req_ptr` - Linear-memory buffer address returned by [`passglass_alloc`].
/// * `req_len` - UTF-8 JSON byte length inside `req_ptr`.
#[expect(
    unsafe_code,
    reason = "Audited Rust 2024 #[unsafe(no_mangle)] WebAssembly C-ABI export; body is 100% safe."
)]
#[unsafe(no_mangle)]
pub extern "C" fn passglass_debug_json(req_ptr: usize, req_len: usize) -> i32 {
    safe_arena::dispatch_debug_handle(req_ptr, req_len)
}

/// Returns the linear-memory byte pointer of the most recent UTF-8 JSON response buffer.
#[expect(
    unsafe_code,
    reason = "Audited Rust 2024 #[unsafe(no_mangle)] WebAssembly C-ABI export; body is 100% safe."
)]
#[unsafe(no_mangle)]
pub extern "C" fn passglass_result_ptr() -> usize {
    safe_arena::result_ptr()
}

/// Returns the byte length of the most recent UTF-8 JSON response buffer.
#[expect(
    unsafe_code,
    reason = "Audited Rust 2024 #[unsafe(no_mangle)] WebAssembly C-ABI export; body is 100% safe."
)]
#[unsafe(no_mangle)]
pub extern "C" fn passglass_result_len() -> usize {
    safe_arena::result_len()
}
