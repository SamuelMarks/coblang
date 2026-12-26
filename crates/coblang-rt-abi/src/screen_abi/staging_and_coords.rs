//! Cohesive `staging_and_coords` submodule for `screen_abi`.

use super::line_editor_abi::{
    editor_cursor_pos, emit_scroll, map_key_to_gnucobol_crt_status, render_display_text,
    resolve_initial_focus, resolve_item_geometry_and_style, step_live_editor_key,
    write_special_registers,
};

use super::tty_console_io::{read_live_key_event, with_screen_state_mut};

use super::{
    HorizNav, LiveAnsiBackend, LiveFieldEditor, RtCoord, RtItemBinding, ScreenRuntimeState,
    StagedItemParams, StagedScreenItem, should_write_live_tty,
};

use coblang_hir::DataCategory;

use coblang_rt_core::{
    desc_codec::decode_field_spec,
    exceptions::ExceptionCode,
    field_ops::{RuntimeMoveSourceKind, runtime_execute_move},
};

use coblang_screen::{
    ColSpec, CrtStatusCode, CursorPosition, CursorVisibility, KeyEvent, LineSpec, ScreenAttrFlags,
    ScreenDimensions, TerminalBackend,
};

use std::collections::BTreeMap;

/// Stages one read-only or directive screen item (`DISPLAY`, `VALUE`, `FROM`, or `BLANK`/`BELL`).
///
/// # Arguments
///
/// * `screen_id` - Owning `screen_id` (`< 0` for ad-hoc field).
/// * `at_val` - Compact `AT` integer (`< 0` when omitted).
/// * `at_digits` - `4` or `6` when `at_val >= 0`.
/// * `line_kind` - `0=Omitted, 1=Abs, 2=Plus, 3=Minus`.
/// * `line_val` - Row coordinate or offset.
/// * `col_kind` - `0=Omitted, 1=Abs, 2=Plus, 3=Minus`.
/// * `col_val` - Column coordinate or offset.
/// * `attr_bits` - `ScreenAttrFlags` bitmask.
/// * `fg_color` - Foreground color (`< 0` default, `0..=15` color).
/// * `bg_color` - Background color (`< 0` default, `0..=15` color).
/// * `scroll_lines` - Signed scroll lines (`> 0` up, `< 0` down, `0` none).
/// * `width` - Display width (`0` for pure directive).
/// * `mode_flags` - Bit `0`: `repeat_all` (`VALUE ALL`); Bit `1`: `is_figurative_low_value`.
/// * `data_ptr` - Display byte pointer (`null` for pure directive).
/// * `data_len` - Display byte length.
///
/// # Safety
///
/// `data_ptr` must be valid for `data_len` bytes when `data_len > 0`.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI item stager for M19 Screen Engine."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_screen_stage_display_item(
    screen_id: i32,
    at_val: i64,
    at_digits: u32,
    line_kind: u32,
    line_val: i64,
    col_kind: u32,
    col_val: i64,
    attr_bits: u32,
    fg_color: i32,
    bg_color: i32,
    scroll_lines: i32,
    width: u32,
    mode_flags: u32,
    data_ptr: *const u8,
    data_len: usize,
) {
    let bytes = if data_ptr.is_null() || data_len == 0 {
        Vec::new()
    } else {
        // SAFETY: Caller guarantees `[data_ptr..data_ptr + data_len)` is readable when `data_len > 0`.
        let s = unsafe { core::slice::from_raw_parts(data_ptr, data_len) };
        s.to_vec()
    };
    let binding = if width == 0 && bytes.is_empty() {
        RtItemBinding::ActionOnly
    } else {
        let repeat_all = (mode_flags & 1) != 0;
        let low_values_noop =
            (mode_flags & 2) != 0 || (!bytes.is_empty() && bytes.iter().all(|&b| b == 0));
        RtItemBinding::DisplayOnly {
            bytes,
            repeat_all,
            low_values_noop,
        }
    };
    let eff_w = if width > 0 {
        u16::try_from(width).unwrap_or(80)
    } else {
        u16::try_from(data_len).unwrap_or(0)
    };
    push_staged_item(
        StagedItemParams {
            screen_id,
            at_val,
            at_digits,
            line_kind,
            line_val,
            col_kind,
            col_val,
            attr_bits,
            fg_color,
            bg_color,
            prompt_byte: -1,
            scroll_lines,
            width: eff_w,
        },
        binding,
    );
}

/// Stages one editable screen field (`TO`, `USING`, `FROM ... TO`, or ad-hoc `ACCEPT target`).
///
/// # Arguments
///
/// * `screen_id` - Owning `screen_id` (`< 0` for ad-hoc `ACCEPT`).
/// * `at_val` - Compact `AT` integer (`< 0` when omitted).
/// * `at_digits` - `4` or `6`.
/// * `line_kind` - `0=Omitted, 1=Abs, 2=Plus, 3=Minus`.
/// * `line_val` - Row coordinate or offset.
/// * `col_kind` - `0=Omitted, 1=Abs, 2=Plus, 3=Minus`.
/// * `col_val` - Column coordinate or offset.
/// * `attr_bits` - `ScreenAttrFlags` bitmask.
/// * `force_no_update` - Non-zero when `NO UPDATE` was specified.
/// * `fg_color` - Foreground color (`< 0` default).
/// * `bg_color` - Background color (`< 0` default).
/// * `prompt_byte` - Prompt ASCII byte (`< 0` when `PROMPT` disabled).
/// * `width` - Editable cell width (`>= 1`).
/// * `preload_edit` - Non-zero when initial value pre-populates the edit buffer (`USING` or `UPDATE`).
/// * `init_ptr` - Initial display byte pointer (`null` for blank).
/// * `init_len` - Initial display byte length.
/// * `dst_ptr` - Destination COBOL field pointer.
/// * `dst_len` - Destination COBOL field byte length.
/// * `dst_spec_ptr` - Serialized `RuntimeFieldSpec` byte slice pointer.
/// * `dst_spec_len` - Byte length of `dst_spec_ptr`.
///
/// # Safety
///
/// Non-null pointers must remain valid through the immediately following `execute_display` / `execute_accept` call.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI editable field stager for M19 Screen Engine."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_screen_stage_edit_item(
    screen_id: i32,
    at_val: i64,
    at_digits: u32,
    line_kind: u32,
    line_val: i64,
    col_kind: u32,
    col_val: i64,
    attr_bits: u32,
    force_no_update: i32,
    fg_color: i32,
    bg_color: i32,
    prompt_byte: i32,
    width: u32,
    preload_edit: i32,
    init_ptr: *const u8,
    init_len: usize,
    dst_ptr: *mut u8,
    dst_len: usize,
    dst_spec_ptr: *const u8,
    dst_spec_len: usize,
) {
    let init_bytes = if init_ptr.is_null() || init_len == 0 {
        Vec::new()
    } else {
        // SAFETY: Caller passes valid initial buffer when `init_len > 0`.
        let s = unsafe { core::slice::from_raw_parts(init_ptr, init_len) };
        s.to_vec()
    };
    let dst_spec = if dst_spec_ptr.is_null() || dst_spec_len == 0 {
        Vec::new()
    } else {
        // SAFETY: Caller passes valid static `RuntimeFieldSpec` bytes when `dst_spec_len > 0`.
        let s = unsafe { core::slice::from_raw_parts(dst_spec_ptr, dst_spec_len) };
        s.to_vec()
    };
    let eff_w = u16::try_from(width.max(1)).unwrap_or(1);
    push_staged_item(
        StagedItemParams {
            screen_id,
            at_val,
            at_digits,
            line_kind,
            line_val,
            col_kind,
            col_val,
            attr_bits,
            fg_color,
            bg_color,
            prompt_byte,
            scroll_lines: 0,
            width: eff_w,
        },
        RtItemBinding::Editable {
            init_bytes,
            preload_edit: preload_edit != 0 && force_no_update == 0,
            dst_addr: dst_ptr.addr(),
            dst_len,
            dst_spec,
        },
    );
}

/// Internal helper pushing a [`StagedScreenItem`] onto `SCREEN_STATE.staged`.
///
/// # Arguments
///
/// * `params` - Geometry and attribute configuration.
/// * `binding` - Display-only, editable, or action-only payload.
pub(super) fn push_staged_item(params: StagedItemParams, binding: RtItemBinding) {
    let sid = u32::try_from(params.screen_id).ok();
    let at_compact = u32::try_from(params.at_val)
        .ok()
        .map(|v| (v, u8::try_from(params.at_digits).unwrap_or(4)));
    let prompt = u8::try_from(params.prompt_byte).ok();
    with_screen_state_mut(|st| {
        let raw_line_ov = params.line_kind == 1 && params.line_val > i64::from(st.dims.rows.get());
        let raw_col_ov = params.col_kind == 1 && params.col_val > i64::from(st.dims.cols.get());
        st.staged.push(StagedScreenItem {
            screen_id: sid,
            at_compact,
            line: RtCoord::decode(params.line_kind, params.line_val).to_line_spec(),
            col: RtCoord::decode(params.col_kind, params.col_val).to_col_spec(),
            raw_line_overflow: raw_line_ov,
            raw_col_overflow: raw_col_ov,
            attr_bits: params.attr_bits,
            fg_color: params.fg_color,
            bg_color: params.bg_color,
            width: params.width,
            prompt_byte: prompt,
            scroll_lines: params.scroll_lines,
            binding,
        });
    });
}

/// Evaluates whether `item` triggers coordinate overflow and/or `EC-SCREEN-*` conditions.
///
/// # Arguments
///
/// * `item` - Staged screen item to inspect.
/// * `dims` - Active terminal dimensions.
/// * `raised` - Output accumulator of `EC-SCREEN-*` exception codes.
pub(super) fn collect_item_coord_exceptions(
    item: &StagedScreenItem,
    dims: ScreenDimensions,
    raised: &mut Vec<ExceptionCode>,
) -> bool {
    let mut line_overflow = item.raw_line_overflow;
    let mut col_overflow = item.raw_col_overflow;
    if let LineSpec::Absolute(r) = item.line
        && r > dims.rows
    {
        line_overflow = true;
    }
    if let ColSpec::Absolute(c) = item.col
        && c > dims.cols
    {
        col_overflow = true;
    }
    let mut at_zero_line = false;
    let mut at_zero_col = false;
    if let Some((at_v, at_d)) = item.at_compact {
        let (raw_r, raw_c) = if at_d >= 6 {
            (at_v / 1000, at_v % 1000)
        } else {
            (at_v / 100, at_v % 100)
        };
        if raw_r == 0 {
            at_zero_line = true;
        } else if raw_r > u32::from(dims.rows.get()) {
            line_overflow = true;
        }
        if raw_c == 0 {
            at_zero_col = true;
        } else if raw_c > u32::from(dims.cols.get()) {
            col_overflow = true;
        }
    }
    if line_overflow || at_zero_line || item.line == LineSpec::Zero {
        raised.push(ExceptionCode::EcScreenLineNumber);
    }
    if col_overflow || at_zero_col || item.col == ColSpec::Zero {
        raised.push(ExceptionCode::EcScreenStartingColumn);
    }
    line_overflow || col_overflow
}

/// Renders a single [`StagedScreenItem`] onto `backend` during `DISPLAY`, returning `true` on coordinate overflow.
///
/// # Arguments
///
/// * `item` - Staged screen item to render.
/// * `overrides` - Active `SET ... ATTRIBUTE` map.
/// * `dims` - Virtual terminal dimensions.
/// * `cur` - Mutable cursor position.
/// * `at_origin` - Mutable flag tracking initial home position.
/// * `backend` - Output VT100 backend.
/// * `raised` - Output accumulator of `EC-SCREEN-*` exception codes.
pub(super) fn render_one_display_item(
    item: &StagedScreenItem,
    overrides: &BTreeMap<u32, (u32, u32)>,
    dims: ScreenDimensions,
    cur: &mut CursorPosition,
    at_origin: &mut bool,
    backend: &mut LiveAnsiBackend<'_>,
    raised: &mut Vec<ExceptionCode>,
) -> bool {
    let overflow = collect_item_coord_exceptions(item, dims, raised);
    let (pos, style, flags) =
        resolve_item_geometry_and_style(item, overrides, dims, cur, at_origin);
    if item.scroll_lines != 0 {
        emit_scroll(backend, item.scroll_lines);
    }
    if flags.contains(ScreenAttrFlags::BLANK_SCREEN) {
        let _ignored = backend.clear_screen(style);
    }
    if flags.contains(ScreenAttrFlags::BLANK_LINE) {
        let _ignored = backend.clear_line(pos.row, style);
    }
    if flags.contains(ScreenAttrFlags::ERASE_EOS) {
        let _ignored = backend.erase_to_end_of_screen(pos, style);
    }
    if flags.contains(ScreenAttrFlags::ERASE_EOL) {
        let _ignored = backend.erase_to_end_of_line(pos, style);
    }
    if flags.contains(ScreenAttrFlags::BELL) {
        let _ignored = backend.ring_bell();
    }
    match &item.binding {
        RtItemBinding::ActionOnly => {}
        RtItemBinding::DisplayOnly {
            bytes,
            repeat_all,
            low_values_noop,
        } => {
            if *low_values_noop {
                let _ignored = backend.set_cursor(pos);
                *cur = pos;
            } else {
                let text = render_display_text(bytes, *repeat_all, item.width as usize, flags);
                *cur = backend.write_span_pos(pos, &text, style);
            }
        }
        RtItemBinding::Editable { init_bytes, .. } => {
            let text = if flags.contains(ScreenAttrFlags::SECURE) {
                "*".repeat(item.width as usize)
            } else {
                render_display_text(init_bytes, false, item.width as usize, flags)
            };
            *cur = backend.write_span_pos(pos, &text, style);
        }
    }
    overflow
}

/// Executes all staged items as a `DISPLAY` statement, updating `CRT STATUS` on coordinate overflow.
/// Returns `1` on coordinate overflow or `0` (`OK`).
///
/// # Arguments
///
/// * `_cursor_reg_ptr` - Reserved `SPECIAL-NAMES. CURSOR` storage pointer (unused on `DISPLAY`).
/// * `_cursor_reg_len` - Reserved byte length of `_cursor_reg_ptr`.
/// * `crt_status_ptr` - Optional `SPECIAL-NAMES. CRT STATUS` storage pointer (`null` when none).
/// * `crt_status_len` - Byte length of `crt_status_ptr` (`3` or `4`).
/// * `cob_crt_ptr` - Implicit `COB-CRT-STATUS` (`PIC 9(4)`) storage pointer.
///
/// # Safety
///
/// Non-null register pointers must be writable for their corresponding byte lengths.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI `DISPLAY` executor for M19 Screen Engine."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_screen_execute_display(
    _cursor_reg_ptr: *mut u8,
    _cursor_reg_len: usize,
    crt_status_ptr: *mut u8,
    crt_status_len: usize,
    cob_crt_ptr: *mut u8,
) -> i32 {
    let mut raised = Vec::new();
    let rc = with_screen_state_mut(|st| {
        let write_tty = should_write_live_tty(st.stdout_fd, st.stdin_fd);
        let items = std::mem::take(&mut st.staged);
        let overrides = st.attr_overrides.clone();
        let dims = st.dims;
        let mut cur = st.cursor;
        let mut at_origin = cur == CursorPosition::HOME;
        let mut backend = LiveAnsiBackend {
            dims,
            cursor: cur,
            visibility: CursorVisibility::Normal,
            capture: &mut st.captured_ansi,
            grid: &mut st.virtual_grid,
            write_stdout: write_tty,
        };

        let mut coord_overflow = false;
        for item in &items {
            if render_one_display_item(
                item,
                &overrides,
                dims,
                &mut cur,
                &mut at_origin,
                &mut backend,
                &mut raised,
            ) {
                coord_overflow = true;
            }
        }
        let _ignored = backend.flush();
        st.cursor = cur;
        if coord_overflow {
            // SAFETY: Register pointers validated by caller; `null_mut()` skips `CURSOR` update.
            unsafe {
                write_special_registers(
                    CrtStatusCode::SCREEN_ERROR,
                    cur,
                    core::ptr::null_mut(),
                    0,
                    crt_status_ptr,
                    crt_status_len,
                    cob_crt_ptr,
                );
            }
        }
        i32::from(coord_overflow)
    });
    for ec in raised {
        crate::m13_abi::note_runtime_exception(ec, "DISPLAY", "", true);
    }
    rc
}

/// Renders static prompts and builds [`LiveFieldEditor`] entries for [`coblang_rt_screen_execute_accept`].
///
/// # Arguments
///
/// * `items` - Staged screen items for this `ACCEPT`.
/// * `overrides` - Active `SET ... ATTRIBUTE` map.
/// * `dims` - Virtual terminal dimensions.
/// * `cur` - Mutable cursor position.
/// * `backend` - Output VT100 backend.
pub(super) fn stage_accept_editors(
    items: &[StagedScreenItem],
    overrides: &BTreeMap<u32, (u32, u32)>,
    dims: ScreenDimensions,
    cur: &mut CursorPosition,
    backend: &mut LiveAnsiBackend<'_>,
) -> Vec<LiveFieldEditor> {
    let mut at_origin = *cur == CursorPosition::HOME;
    let mut editors = Vec::new();
    for item in items {
        let (pos, style, flags) =
            resolve_item_geometry_and_style(item, overrides, dims, cur, &mut at_origin);
        if flags.contains(ScreenAttrFlags::BELL) {
            let _ignored = backend.ring_bell();
        }
        match &item.binding {
            RtItemBinding::ActionOnly => {}
            RtItemBinding::DisplayOnly {
                bytes,
                repeat_all,
                low_values_noop,
            } => {
                if !*low_values_noop {
                    let text = render_display_text(bytes, *repeat_all, item.width as usize, flags);
                    *cur = backend.write_span_pos(pos, &text, style);
                }
            }
            RtItemBinding::Editable {
                init_bytes,
                preload_edit,
                dst_addr,
                dst_len,
                dst_spec,
            } => {
                let w = item.width.max(1) as usize;
                let mut chars = vec![' '; w];
                if *preload_edit {
                    for (dst_c, &b) in chars.iter_mut().zip(init_bytes.iter()) {
                        *dst_c = if (0x20..0x7F).contains(&b) {
                            char::from(b)
                        } else {
                            ' '
                        };
                    }
                }
                let ed = LiveFieldEditor {
                    pos,
                    style,
                    flags,
                    prompt_byte: item.prompt_byte,
                    width: item.width.max(1),
                    chars,
                    dst_addr: *dst_addr,
                    dst_len: *dst_len,
                    dst_spec: dst_spec.clone(),
                };
                draw_live_editor(&ed, backend);
                let end_col = pos.col.advance_clamped(ed.width, dims.cols);
                *cur = CursorPosition::new(pos.row, end_col);
                editors.push(ed);
            }
        }
    }
    let _ignored = backend.flush();
    editors
}

/// Executes all staged items as an interactive `ACCEPT` statement, returning `1` on exception
/// (`Escape`, `F1`..`F64`, `PageUp`/`PageDown`, `Timeout`, `Eof`) or `0` on normal completion.
///
/// # Arguments
///
/// * `timeout_ms` - Timeout in milliseconds (`<= 0` when no `TIMEOUT` clause).
/// * `initial_field_cursor` - Initial 1-based inline `CURSOR` offset (`<= 0` when omitted).
/// * `out_field_cursor` - Output 1-based inline `CURSOR` offset (`null` when omitted).
/// * `cursor_reg_ptr` - Optional `SPECIAL-NAMES. CURSOR` storage pointer.
/// * `cursor_reg_len` - Byte length of `cursor_reg_ptr` (`4` or `6`).
/// * `crt_status_ptr` - Optional `SPECIAL-NAMES. CRT STATUS` storage pointer.
/// * `crt_status_len` - Byte length of `crt_status_ptr` (`3` or `4`).
/// * `cob_crt_ptr` - Implicit `COB-CRT-STATUS` (`PIC 9(4)`) storage pointer.
///
/// # Safety
///
/// Non-null output and register pointers must be writable for their declared widths.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI `ACCEPT` executor for M19 Screen Engine."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_screen_execute_accept(
    timeout_ms: i64,
    initial_field_cursor: i64,
    out_field_cursor: *mut i64,
    cursor_reg_ptr: *mut u8,
    cursor_reg_len: usize,
    crt_status_ptr: *mut u8,
    crt_status_len: usize,
    cob_crt_ptr: *mut u8,
) -> i32 {
    let eff_timeout = u32::try_from(timeout_ms).ok().filter(|&ms| ms > 0);

    with_screen_state_mut(|st| {
        let write_tty = should_write_live_tty(st.stdout_fd, st.stdin_fd);
        let items = std::mem::take(&mut st.staged);
        let overrides = st.attr_overrides.clone();
        let dims = st.dims;
        let mut cur = st.cursor;

        let mut editors = {
            let mut backend = LiveAnsiBackend {
                dims,
                cursor: cur,
                visibility: CursorVisibility::Normal,
                capture: &mut st.captured_ansi,
                grid: &mut st.virtual_grid,
                write_stdout: write_tty,
            };
            stage_accept_editors(&items, &overrides, dims, &mut cur, &mut backend)
        };

        // `ACCEPT OMITTED` or screen with 0 editable fields: wait for a single keystroke!
        if editors.is_empty() {
            let key = read_live_key_event(
                st.stdin_fd,
                &mut st.injected_keys,
                &mut st.stdin_lookahead,
                eff_timeout,
                true,
            );
            if let KeyEvent::Mouse { position, .. } = key {
                cur = position.clamp_to(dims);
                st.cursor = cur;
            }
            let status = map_key_to_gnucobol_crt_status(key);
            // SAFETY: Validated register pointers.
            unsafe {
                write_special_registers(
                    status,
                    cur,
                    cursor_reg_ptr,
                    cursor_reg_len,
                    crt_status_ptr,
                    crt_status_len,
                    cob_crt_ptr,
                );
            }
            return i32::from(status.get() != 0);
        }

        // Determine initial `(field_idx, char_offset)` from inline `CURSOR` or `SPECIAL-NAMES. CURSOR`.
        let (mut field_idx, mut char_offset) = resolve_initial_focus(
            &editors,
            initial_field_cursor,
            cursor_reg_ptr,
            cursor_reg_len,
        );
        let (final_status, mouse_pos) = run_live_accept_loop(
            st,
            &mut editors,
            &mut field_idx,
            &mut char_offset,
            eff_timeout,
            write_tty,
        );

        let final_pos = mouse_pos.map_or_else(
            || editor_cursor_pos(&editors, field_idx, char_offset, dims),
            |p| p.clamp_to(dims),
        );
        st.cursor = final_pos;
        if !out_field_cursor.is_null() {
            // SAFETY: Validated `i64` output slot.
            unsafe {
                *out_field_cursor = i64::try_from(char_offset.saturating_add(1)).unwrap_or(1);
            };
        }
        // SAFETY: Validated register pointers.
        unsafe {
            write_special_registers(
                final_status,
                final_pos,
                cursor_reg_ptr,
                cursor_reg_len,
                crt_status_ptr,
                crt_status_len,
                cob_crt_ptr,
            );
        }
        i32::from(final_status.get() != 0)
    })
}

/// Runs the interactive key-polling loop across `editors` until a terminating key completes.
///
/// # Arguments
///
/// * `st` - Mutable [`ScreenRuntimeState`].
/// * `editors` - Mutable field editors.
/// * `field_idx` - Mutable focused editor index.
/// * `char_offset` - Mutable character offset within `editors[*field_idx]`.
/// * `eff_timeout` - Optional per-key timeout in milliseconds.
/// * `write_tty` - Whether live ANSI sequences are echoed to `stdout`.
pub(super) fn run_live_accept_loop(
    st: &mut ScreenRuntimeState,
    editors: &mut [LiveFieldEditor],
    field_idx: &mut usize,
    char_offset: &mut usize,
    eff_timeout: Option<u32>,
    write_tty: bool,
) -> (CrtStatusCode, Option<CursorPosition>) {
    let dims = st.dims;
    let mut insert_on = false;
    let mut emit_ready = true;
    loop {
        let cur_ed_pos = editor_cursor_pos(editors, *field_idx, *char_offset, dims);
        {
            let mut backend = LiveAnsiBackend {
                dims,
                cursor: cur_ed_pos,
                visibility: CursorVisibility::Normal,
                capture: &mut st.captured_ansi,
                grid: &mut st.virtual_grid,
                write_stdout: write_tty,
            };
            let _ignored = backend.set_cursor(cur_ed_pos);
            let _ignored = backend.flush();
        }

        let key = read_live_key_event(
            st.stdin_fd,
            &mut st.injected_keys,
            &mut st.stdin_lookahead,
            eff_timeout,
            std::mem::replace(&mut emit_ready, false),
        );
        let mouse_pos = match key {
            KeyEvent::Mouse { position, .. } => Some(position),
            _ => None,
        };
        let mut backend = LiveAnsiBackend {
            dims,
            cursor: cur_ed_pos,
            visibility: CursorVisibility::Normal,
            capture: &mut st.captured_ansi,
            grid: &mut st.virtual_grid,
            write_stdout: write_tty,
        };
        if let Some(done_status) = step_live_editor_key(
            key,
            editors,
            field_idx,
            char_offset,
            &mut insert_on,
            &mut backend,
        ) {
            let _ignored = backend.set_cursor_visibility(CursorVisibility::Normal);
            let _ignored = backend.flush();
            return (done_status, mouse_pos);
        }
        let _ignored = backend.flush();
    }
}

impl LiveFieldEditor {
    /// Returns `true` if the target field is numeric or numeric-edited.
    pub(super) fn is_numeric_target(&self) -> bool {
        decode_field_spec(&self.dst_spec).is_ok_and(|spec| {
            matches!(
                spec.desc.ty.category(),
                DataCategory::Numeric | DataCategory::NumericEdited
            )
        })
    }

    /// Validates `REQUIRED` (at least one non-space/non-zero) and `FULL` (all cells filled or all blank).
    pub(super) fn satisfies_constraints(&self) -> bool {
        let non_blank_cnt = self.chars.iter().filter(|&&c| c != ' ').count();
        if self.flags.contains(ScreenAttrFlags::REQUIRED) {
            if non_blank_cnt == 0 {
                return false;
            }
            if self.is_numeric_target()
                && self
                    .chars
                    .iter()
                    .all(|&c| matches!(c, ' ' | '0' | '+' | '-' | '.'))
            {
                return false;
            }
        }
        !(self.flags.contains(ScreenAttrFlags::FULL)
            && !self.is_numeric_target()
            && non_blank_cnt > 0
            && non_blank_cnt < self.chars.len())
    }

    /// Commits `self.chars` into `(self.dst_addr, self.dst_len)` via `runtime_execute_move`.
    #[expect(
        unsafe_code,
        reason = "Writes committed field value into caller's COBOL storage."
    )]
    pub(super) fn commit_to_cobol(&self) {
        if self.dst_addr == 0 || self.dst_len == 0 || self.dst_spec.is_empty() {
            return;
        }
        let dst_ptr = core::ptr::with_exposed_provenance_mut::<u8>(self.dst_addr);
        // SAFETY: `self.dst_addr` and `self.dst_len` reference valid COBOL field storage for this `ACCEPT`.
        let dst_slice = unsafe { core::slice::from_raw_parts_mut(dst_ptr, self.dst_len) };
        if self.is_numeric_target() {
            let text: String = self.chars.iter().collect();
            let trimmed = text.trim();
            let neg = trimmed.starts_with('-') || trimmed.ends_with('-');
            let mut cleaned = String::with_capacity(trimmed.len() + 1);
            if neg {
                cleaned.push('-');
            }
            let mut saw_digit = false;
            let mut saw_dot = false;
            for ch in trimmed.chars() {
                if ch == '.' && !saw_dot {
                    saw_dot = true;
                    cleaned.push('.');
                } else if ch.is_ascii_digit() {
                    saw_digit = true;
                    cleaned.push(ch);
                }
            }
            if !saw_digit {
                cleaned.push('0');
            }
            let _ignored = runtime_execute_move(
                RuntimeMoveSourceKind::DecimalAscii,
                cleaned.as_bytes(),
                &[],
                dst_slice,
                &self.dst_spec,
            );
        } else {
            let mut raw_bytes: Vec<u8> = self.chars.iter().map(|&c| c as u8).collect();
            if self.flags.contains(ScreenAttrFlags::ZERO_FILL) {
                for b in &mut raw_bytes {
                    if *b == b' ' {
                        *b = b'0';
                    }
                }
            }
            let _ignored = runtime_execute_move(
                RuntimeMoveSourceKind::AlphanumericLiteral,
                &raw_bytes,
                &[],
                dst_slice,
                &self.dst_spec,
            );
        }
    }
}

/// Renders an editable field (`SECURE` `*`, `NO-ECHO`, or `PROMPT` fill) onto `backend`.
///
/// # Arguments
///
/// * `ed` - Active [`LiveFieldEditor`] state.
/// * `backend` - Output VT100 backend.
pub(super) fn draw_live_editor(ed: &LiveFieldEditor, backend: &mut LiveAnsiBackend<'_>) {
    let prompt_ch = ed
        .prompt_byte
        .or_else(|| ed.flags.contains(ScreenAttrFlags::PROMPT).then_some(b'_'))
        .map(char::from);
    let mut rendered = String::with_capacity(ed.chars.len());
    for &c in &ed.chars {
        if ed.flags.contains(ScreenAttrFlags::SECURE) {
            rendered.push(if c == ' ' {
                prompt_ch.unwrap_or(' ')
            } else {
                '*'
            });
        } else if c == ' '
            && let Some(p) = prompt_ch
        {
            rendered.push(p);
        } else {
            rendered.push(c);
        }
    }
    let _ignored = backend.write_span(ed.pos, &rendered, ed.style);
}

/// Handles horizontal cursor navigation (`Home`, `End`, `Left`, `Right`, `AltLeft`, `AltRight`) inside [`step_live_editor_key`].
///
/// # Arguments
///
/// * `nav` - Navigation [`HorizNav`] command.
/// * `editors` - Active field editors.
/// * `field_idx` - Mutable focused editor index.
/// * `char_offset` - Mutable character offset within `editors[*field_idx]`.
pub(super) fn step_editor_horizontal_nav(
    nav: HorizNav,
    editors: &[LiveFieldEditor],
    field_idx: &mut usize,
    char_offset: &mut usize,
) {
    match nav {
        HorizNav::Home => {
            for ed in editors.iter().skip(*field_idx).take(1) {
                let first_non_space = ed.chars.iter().position(|&c| c != ' ').unwrap_or(0);
                *char_offset = if *char_offset == 0 && first_non_space > 0 {
                    first_non_space
                } else {
                    0
                };
            }
        }
        HorizNav::End => {
            for ed in editors.iter().skip(*field_idx).take(1) {
                let max_cell = ed.chars.len().saturating_sub(1);
                let after_last = ed
                    .chars
                    .iter()
                    .rposition(|&c| c != ' ')
                    .map_or(0, |p| (p + 1).min(max_cell));
                *char_offset = if *char_offset == after_last {
                    max_cell
                } else {
                    after_last
                };
            }
        }
        HorizNav::Left => {
            if *char_offset > 0 {
                *char_offset -= 1;
            } else if *field_idx > 0 {
                *field_idx -= 1;
                for e in editors.iter().skip(*field_idx).take(1) {
                    *char_offset = e.chars.len().saturating_sub(1);
                }
            }
        }
        HorizNav::Right => {
            let mut max_c = 0;
            for e in editors.iter().skip(*field_idx).take(1) {
                max_c = e.chars.len().saturating_sub(1);
            }
            if *char_offset < max_c {
                *char_offset += 1;
            } else if *field_idx + 1 < editors.len() {
                *field_idx += 1;
                *char_offset = 0;
            }
        }
        HorizNav::AltLeft => {
            for ed in editors.iter().skip(*field_idx).take(1) {
                let mut p = (*char_offset).min(ed.chars.len());
                while p > 0 && ed.chars.get(p - 1) == Some(&' ') {
                    p -= 1;
                }
                while p > 0 && ed.chars.get(p - 1) != Some(&' ') {
                    p -= 1;
                }
                *char_offset = p;
            }
        }
        HorizNav::AltRight => {
            for ed in editors.iter().skip(*field_idx).take(1) {
                let max_c = ed.chars.len().saturating_sub(1);
                let mut p = *char_offset;
                while p < max_c && ed.chars.get(p) != Some(&' ') {
                    p += 1;
                }
                while p < max_c && ed.chars.get(p) == Some(&' ') {
                    p += 1;
                }
                *char_offset = p.min(max_c);
            }
        }
    }
}
