//! Cohesive `line_editor_abi` submodule for `screen_abi`.

use super::staging_and_coords::{draw_live_editor, step_editor_horizontal_nav};

use super::tty_console_io::{with_screen_state, with_screen_state_mut};

use super::{
    COMBINED_COLOR_TAG, DeleteNav, HorizNav, LiveAnsiBackend, LiveFieldEditor, ManagedGcWindow,
    ScreenRuntimeState, StagedScreenItem,
};

use coblang_screen::{
    AtCompactSpec, CellStyle, ColSpec, CrtStatusCode, CursorFormat, CursorPosition,
    CursorVisibility, KeyEvent, LineSpec, ScreenAttrFlags, ScreenCol, ScreenColor,
    ScreenDimensions, ScreenRow, TerminalBackend, VirtualGridBackend,
    unpack_combined_color_bitmask,
};

use std::collections::BTreeMap;

/// Handles a printable `KeyEvent::Char(ch)` in [`step_live_editor_key`].
///
/// # Arguments
///
/// * `ch` - Typed character.
/// * `editors` - Mutable field editors.
/// * `field_idx` - Mutable focused editor index.
/// * `char_offset` - Mutable character offset within `editors[*field_idx]`.
/// * `insert_on` - Whether insert mode is active.
/// * `backend` - Output VT100 backend.
pub(super) fn step_editor_char_input(
    ch: char,
    editors: &mut [LiveFieldEditor],
    field_idx: &mut usize,
    char_offset: &mut usize,
    insert_on: bool,
    backend: &mut LiveAnsiBackend<'_>,
) -> Option<CrtStatusCode> {
    let mut is_auto = false;
    let mut max_c = 0;
    let mut valid_after = true;
    for ed in editors.iter_mut().skip(*field_idx).take(1) {
        if ed.is_numeric_target() && !matches!(ch, '0'..='9' | ' ' | '+' | '-' | '.') {
            let _ignored = backend.ring_bell();
            return None;
        }
        let len = ed.chars.len();
        if insert_on {
            if ed.chars.last() == Some(&' ') {
                let _ignored = ed.chars.pop();
                ed.chars.insert(*char_offset, ch);
            } else {
                let _ignored = backend.ring_bell();
                return None;
            }
        } else {
            for slot in ed.chars.iter_mut().skip(*char_offset).take(1) {
                *slot = ch;
            }
        }
        draw_live_editor(ed, backend);
        is_auto = ed.flags.contains(ScreenAttrFlags::AUTO);
        max_c = len.saturating_sub(1);
        valid_after = ed.satisfies_constraints();
    }
    if *char_offset < max_c {
        *char_offset += 1;
        return None;
    }
    if !is_auto {
        return None;
    }
    if !valid_after {
        let _ignored = backend.ring_bell();
        return None;
    }
    if *field_idx + 1 < editors.len() {
        *field_idx += 1;
        *char_offset = 0;
        return None;
    }
    finish_accept_if_valid(
        CrtStatusCode::NORMAL_COMPLETION,
        editors,
        field_idx,
        char_offset,
        backend,
    )
}

/// Handles `Backspace`, `Delete`, and `AltDelete` editing keys inside [`step_live_editor_key`].
///
/// # Arguments
///
/// * `nav` - Deletion [`DeleteNav`] command.
/// * `editors` - Mutable field editors.
/// * `field_idx` - Focused editor index.
/// * `char_offset` - Mutable character offset within `editors[field_idx]`.
/// * `backend` - Output VT100 backend.
pub(super) fn step_editor_delete_key(
    nav: DeleteNav,
    editors: &mut [LiveFieldEditor],
    field_idx: usize,
    char_offset: &mut usize,
    backend: &mut LiveAnsiBackend<'_>,
) {
    match nav {
        DeleteNav::Backspace => {
            if *char_offset > 0 {
                *char_offset -= 1;
                for ed in editors.iter_mut().skip(field_idx).take(1) {
                    let _ignored = ed.chars.remove(*char_offset);
                    ed.chars.push(' ');
                    draw_live_editor(ed, backend);
                }
            }
        }
        DeleteNav::Delete => {
            for ed in editors.iter_mut().skip(field_idx).take(1) {
                let _ignored = ed.chars.remove(*char_offset);
                ed.chars.push(' ');
                draw_live_editor(ed, backend);
            }
        }
        DeleteNav::AltDelete => {
            for ed in editors.iter_mut().skip(field_idx).take(1) {
                for slot in ed.chars.iter_mut().skip(*char_offset) {
                    *slot = ' ';
                }
                draw_live_editor(ed, backend);
            }
        }
    }
}

/// Processes one [`KeyEvent`] in the interactive `ACCEPT` loop, returning `Some(status)` when done.
///
/// # Arguments
///
/// * `key` - Decoded [`KeyEvent`].
/// * `editors` - Mutable field editors.
/// * `field_idx` - Mutable focused editor index.
/// * `char_offset` - Mutable character offset within `editors[*field_idx]`.
/// * `insert_on` - Mutable insert-mode toggle.
/// * `backend` - Output VT100 backend.
pub(super) fn step_live_editor_key(
    key: KeyEvent,
    editors: &mut [LiveFieldEditor],
    field_idx: &mut usize,
    char_offset: &mut usize,
    insert_on: &mut bool,
    backend: &mut LiveAnsiBackend<'_>,
) -> Option<CrtStatusCode> {
    match key {
        KeyEvent::Insert => {
            *insert_on = !*insert_on;
            let vis = if *insert_on {
                CursorVisibility::High
            } else {
                CursorVisibility::Normal
            };
            let _ignored = backend.set_cursor_visibility(vis);
            None
        }
        KeyEvent::Home => {
            step_editor_horizontal_nav(HorizNav::Home, editors, field_idx, char_offset);
            None
        }
        KeyEvent::End => {
            step_editor_horizontal_nav(HorizNav::End, editors, field_idx, char_offset);
            None
        }
        KeyEvent::Left => {
            step_editor_horizontal_nav(HorizNav::Left, editors, field_idx, char_offset);
            None
        }
        KeyEvent::Right => {
            step_editor_horizontal_nav(HorizNav::Right, editors, field_idx, char_offset);
            None
        }
        KeyEvent::AltLeft => {
            step_editor_horizontal_nav(HorizNav::AltLeft, editors, field_idx, char_offset);
            None
        }
        KeyEvent::AltRight => {
            step_editor_horizontal_nav(HorizNav::AltRight, editors, field_idx, char_offset);
            None
        }
        KeyEvent::Backspace | KeyEvent::Delete | KeyEvent::AltDelete => {
            let nav = match key {
                KeyEvent::Backspace => DeleteNav::Backspace,
                KeyEvent::Delete => DeleteNav::Delete,
                _ => DeleteNav::AltDelete,
            };
            step_editor_delete_key(nav, editors, *field_idx, char_offset, backend);
            None
        }
        KeyEvent::Char(ch) => {
            step_editor_char_input(ch, editors, field_idx, char_offset, *insert_on, backend)
        }
        KeyEvent::Tab | KeyEvent::Down => advance_field_or_finish(
            true,
            map_key_to_gnucobol_crt_status(key),
            editors,
            field_idx,
            char_offset,
            backend,
        ),
        KeyEvent::BackTab | KeyEvent::Up => advance_field_or_finish(
            false,
            map_key_to_gnucobol_crt_status(key),
            editors,
            field_idx,
            char_offset,
            backend,
        ),
        KeyEvent::Enter => finish_accept_if_valid(
            CrtStatusCode::NORMAL_COMPLETION,
            editors,
            field_idx,
            char_offset,
            backend,
        ),
        KeyEvent::PageUp
        | KeyEvent::PageDown
        | KeyEvent::Function(_)
        | KeyEvent::Mouse { .. }
        | KeyEvent::Timeout => {
            for ed in editors.iter() {
                ed.commit_to_cobol();
            }
            Some(map_key_to_gnucobol_crt_status(key))
        }
        KeyEvent::Escape => Some(CrtStatusCode::ESCAPE),
        KeyEvent::Eof => {
            for ed in editors.iter() {
                ed.commit_to_cobol();
            }
            Some(CrtStatusCode::NORMAL_COMPLETION)
        }
    }
}

/// Moves focus to the next/previous editor when available, or validates and completes `ACCEPT`.
///
/// # Arguments
///
/// * `forward` - `true` for `Tab`/`Down`, `false` for `BackTab`/`Up`.
/// * `status` - Completion [`CrtStatusCode`] when advancing past boundary.
/// * `editors` - All active field editors.
/// * `field_idx` - Mutable focused editor index.
/// * `char_offset` - Mutable character offset.
/// * `backend` - Output VT100 backend.
pub(super) fn advance_field_or_finish(
    forward: bool,
    status: CrtStatusCode,
    editors: &[LiveFieldEditor],
    field_idx: &mut usize,
    char_offset: &mut usize,
    backend: &mut LiveAnsiBackend<'_>,
) -> Option<CrtStatusCode> {
    if forward && *field_idx + 1 < editors.len() {
        *field_idx += 1;
        *char_offset = 0;
        None
    } else if !forward && *field_idx > 0 {
        *field_idx -= 1;
        *char_offset = 0;
        None
    } else {
        finish_accept_if_valid(status, editors, field_idx, char_offset, backend)
    }
}

/// Validates all editors on Enter / field-end; commits and returns `Some(status)` if valid, else rings bell.
///
/// # Arguments
///
/// * `status` - Completion [`CrtStatusCode`] to return when all constraints pass.
/// * `editors` - All active field editors.
/// * `field_idx` - Mutable focused editor index (redirected to failing editor on violation).
/// * `char_offset` - Mutable character offset.
/// * `backend` - Output VT100 backend.
pub(super) fn finish_accept_if_valid(
    status: CrtStatusCode,
    editors: &[LiveFieldEditor],
    field_idx: &mut usize,
    char_offset: &mut usize,
    backend: &mut LiveAnsiBackend<'_>,
) -> Option<CrtStatusCode> {
    editors
        .iter()
        .position(|e| !e.satisfies_constraints())
        .map_or_else(
            || {
                for ed in editors {
                    ed.commit_to_cobol();
                }
                Some(status)
            },
            |bad_idx| {
                *field_idx = bad_idx;
                *char_offset = 0;
                let _ignored = backend.ring_bell();
                None
            },
        )
}

/// Maps [`KeyEvent`] to `GnuCOBOL` `COB-CRT-STATUS` codes (`8001` for `Timeout` per `screenio.cpy`!).
///
/// # Arguments
///
/// * `key` - Terminating [`KeyEvent`].
pub(super) fn map_key_to_gnucobol_crt_status(key: KeyEvent) -> CrtStatusCode {
    match key {
        KeyEvent::Timeout => CrtStatusCode::try_new(8001).unwrap_or(CrtStatusCode::TIMEOUT),
        KeyEvent::Tab | KeyEvent::Down | KeyEvent::BackTab | KeyEvent::Up | KeyEvent::Enter => {
            CrtStatusCode::NORMAL_COMPLETION
        }
        other => other.to_crt_status(),
    }
}

/// Computes initial `(field_idx, char_offset)` from inline `CURSOR` (`0047`..`0050`) or `SPECIAL-NAMES. CURSOR` (`0055`, `0067`).
///
/// # Arguments
///
/// * `editors` - Staged field editors.
/// * `initial_field_cursor` - 1-based inline `CURSOR` offset (`<= 0` when omitted).
/// * `cursor_reg_ptr` - Optional `SPECIAL-NAMES. CURSOR` buffer pointer.
/// * `cursor_reg_len` - Byte length of `cursor_reg_ptr`.
#[expect(unsafe_code, reason = "Reads optional `SPECIAL-NAMES. CURSOR` buffer.")]
pub(super) fn resolve_initial_focus(
    editors: &[LiveFieldEditor],
    initial_field_cursor: i64,
    cursor_reg_ptr: *const u8,
    cursor_reg_len: usize,
) -> (usize, usize) {
    if initial_field_cursor > 0 {
        let req_1based = usize::try_from(initial_field_cursor).unwrap_or(1).max(1);
        let last_non_space_1based = editors
            .first()
            .and_then(|ed| ed.chars.iter().rposition(|&c| c != ' '))
            .map_or(0, |p| p + 1);
        let max_len = editors.first().map_or(1, |ed| ed.chars.len().max(1));
        let eff_1based = req_1based.min(last_non_space_1based.max(1)).min(max_len);
        return (0, eff_1based.saturating_sub(1));
    }

    if !cursor_reg_ptr.is_null() && (cursor_reg_len == 4 || cursor_reg_len == 6) {
        // SAFETY: Validated non-null `cursor_reg_ptr` of length 4 or 6.
        let buf = unsafe { core::slice::from_raw_parts(cursor_reg_ptr, cursor_reg_len) };
        let fmt = if cursor_reg_len == 6 {
            CursorFormat::SixDigitLllCcc
        } else {
            CursorFormat::FourDigitLlCc
        };
        if let Ok(Some(target_pos)) = fmt.decode(buf) {
            for (idx, ed) in editors.iter().enumerate() {
                if ed.pos.row == target_pos.row {
                    let start_c = ed.pos.col.get();
                    let end_c = start_c.saturating_add(ed.width);
                    if target_pos.col.get() >= start_c && target_pos.col.get() < end_c {
                        return (idx, usize::from(target_pos.col.get() - start_c));
                    }
                }
            }
        }
    }
    (0, 0)
}

/// Returns the screen [`CursorPosition`] of `(field_idx, char_offset)`.
///
/// # Arguments
///
/// * `editors` - Staged field editors.
/// * `field_idx` - Focused editor index.
/// * `char_offset` - Character offset within `editors[field_idx]`.
/// * `dims` - Terminal dimensions.
pub(super) fn editor_cursor_pos(
    editors: &[LiveFieldEditor],
    field_idx: usize,
    char_offset: usize,
    dims: ScreenDimensions,
) -> CursorPosition {
    let mut pos = CursorPosition::HOME;
    for ed in editors.iter().skip(field_idx).take(1) {
        let delta = u16::try_from(char_offset).unwrap_or(0);
        let col = ed.pos.col.advance_clamped(delta, dims.cols);
        pos = CursorPosition::new(ed.pos.row, col);
    }
    pos
}

/// Maps a signed COBOL color attribute (`< 0` = default, `>= 0` = base 8-color low bits) to [`ScreenColor`].
///
/// # Arguments
///
/// * `code` - Signed color code (`< 0` when omitted).
pub(super) fn decode_opt_color(code: i32) -> Option<ScreenColor> {
    u8::try_from(code).ok().map(|c| match c & 7 {
        0 => ScreenColor::Black,
        1 => ScreenColor::Blue,
        2 => ScreenColor::Green,
        3 => ScreenColor::Cyan,
        4 => ScreenColor::Red,
        5 => ScreenColor::Magenta,
        6 => ScreenColor::Brown,
        _ => ScreenColor::White,
    })
}

/// Resolves `(CursorPosition, CellStyle, ScreenAttrFlags)` for one [`StagedScreenItem`].
///
/// # Arguments
///
/// * `item` - Staged screen item.
/// * `overrides` - Active `SET ... ATTRIBUTE` overrides.
/// * `dims` - Terminal dimensions.
/// * `cur` - Mutable cursor position.
/// * `at_origin` - Mutable flag tracking initial home position.
pub(super) fn resolve_item_geometry_and_style(
    item: &StagedScreenItem,
    overrides: &BTreeMap<u32, (u32, u32)>,
    dims: ScreenDimensions,
    cur: &mut CursorPosition,
    at_origin: &mut bool,
) -> (CursorPosition, CellStyle, ScreenAttrFlags) {
    let (mut eff_line, mut eff_col) = (item.line, item.col);
    if let Some((at_v, at_d)) = item.at_compact {
        let spec_opt = if at_d == 6 {
            AtCompactSpec::from_six_digit_lllccc(at_v).ok()
        } else {
            u16::try_from(at_v)
                .ok()
                .and_then(|v| AtCompactSpec::from_four_digit_llcc(v).ok())
        };
        if let Some(at_s) = spec_opt {
            eff_line = at_s.line;
            eff_col = at_s.col;
        }
    }

    let (row, line_explicit) = match eff_line {
        LineSpec::Omitted => (cur.row, false),
        LineSpec::Zero => {
            if *at_origin {
                (ScreenRow::ONE, true)
            } else {
                (cur.row.advance_clamped(1, dims.rows), true)
            }
        }
        LineSpec::Absolute(r) => (r.clamp_max(dims.rows), true),
        LineSpec::RelativePlus(d) => (cur.row.advance_clamped(d.max(1), dims.rows), true),
        LineSpec::RelativeMinus(d) => (cur.row.retreat_clamped(d.max(1)), true),
    };
    let col = match eff_col {
        ColSpec::Omitted => {
            if line_explicit {
                ScreenCol::ONE
            } else {
                cur.col
            }
        }
        ColSpec::Zero => {
            if eff_line == LineSpec::Omitted {
                cur.col
            } else {
                ScreenCol::ONE
            }
        }
        ColSpec::Absolute(c) => c.clamp_max(dims.cols),
        ColSpec::RelativePlus(d) => {
            if line_explicit {
                ScreenCol::ONE.advance_clamped(d.saturating_sub(1), dims.cols)
            } else {
                cur.col.advance_clamped(d.saturating_sub(1), dims.cols)
            }
        }
        ColSpec::RelativeMinus(d) => cur.col.retreat_clamped(d),
    };
    *at_origin = false;
    let pos = CursorPosition::new(row, col);
    *cur = pos;

    let mut bits = item.attr_bits;
    if let Some(sid) = item.screen_id
        && let Some(&(on_b, off_b)) = overrides.get(&sid)
    {
        bits = (bits | on_b) & !off_b;
    }
    let fg = if item.fg_color >= 0 && (item.fg_color & COMBINED_COLOR_TAG) != 0 {
        let raw = u32::from_ne_bytes(item.fg_color.to_ne_bytes()) & 0x00FF_FFFF;
        let (comb_fg, _, comb_flags) = unpack_combined_color_bitmask(raw);
        bits |= comb_flags.bits();
        comb_fg
    } else {
        if item.fg_color >= 8 {
            bits |= ScreenAttrFlags::HIGHLIGHT.bits();
        }
        decode_opt_color(item.fg_color)
    };
    let bg = if item.bg_color >= 0 && (item.bg_color & COMBINED_COLOR_TAG) != 0 {
        let raw = u32::from_ne_bytes(item.bg_color.to_ne_bytes()) & 0x00FF_FFFF;
        let (_, comb_bg, comb_flags) = unpack_combined_color_bitmask(raw);
        bits |= comb_flags.bits();
        comb_bg
    } else {
        decode_opt_color(item.bg_color)
    };
    let flags = ScreenAttrFlags::from_bits_retain(bits);
    let style = CellStyle {
        fg,
        bg,
        attrs: flags,
    };
    (pos, style, flags)
}

/// Renders display bytes into an exact `width`-character `String`.
///
/// # Arguments
///
/// * `bytes` - Raw COBOL source bytes.
/// * `repeat_all` - Whether to cycle `bytes` across `width` (`ALL "..."`).
/// * `width` - Target cell width.
/// * `flags` - Active [`ScreenAttrFlags`] (`BLANK_WHEN_ZERO`, etc.).
pub(super) fn render_display_text(
    bytes: &[u8],
    repeat_all: bool,
    width: usize,
    flags: ScreenAttrFlags,
) -> String {
    let w = width.max(bytes.len()).max(1);
    let raw: Vec<u8> = if repeat_all && !bytes.is_empty() {
        bytes.iter().copied().cycle().take(w).collect()
    } else {
        let mut v = bytes.to_vec();
        v.resize(w, b' ');
        v.truncate(w);
        v
    };
    if flags.contains(ScreenAttrFlags::BLANK_WHEN_ZERO)
        && raw
            .iter()
            .all(|&b| matches!(b, b'0' | b' ' | b'+' | b'-' | b'.'))
    {
        return " ".repeat(w);
    }
    raw.into_iter()
        .map(|b| {
            if (0x20..0x7F).contains(&b) {
                char::from(b)
            } else {
                ' '
            }
        })
        .collect()
}

/// Emits ANSI scroll escape sequence (`CSI n S` up / `CSI n T` down).
///
/// # Arguments
///
/// * `backend` - Output VT100 backend.
/// * `lines` - Signed scroll line count (`> 0` up, `< 0` down).
pub(super) fn emit_scroll(backend: &mut LiveAnsiBackend<'_>, lines: i32) {
    if lines > 0 {
        let seq = format!("\x1b[{lines}S");
        backend.emit_bytes(seq.as_bytes());
    } else {
        let n = lines.unsigned_abs();
        let seq = format!("\x1b[{n}T");
        backend.emit_bytes(seq.as_bytes());
    }
}

/// Writes `status` and `pos` into `SPECIAL-NAMES. CURSOR`, `CRT STATUS`, and `COB-CRT-STATUS`.
///
/// # Arguments
///
/// * `status` - Resulting [`CrtStatusCode`].
/// * `pos` - Resulting [`CursorPosition`].
/// * `cursor_reg_ptr` - Optional `SPECIAL-NAMES. CURSOR` buffer pointer.
/// * `cursor_reg_len` - Byte length of `cursor_reg_ptr`.
/// * `crt_status_ptr` - Optional `SPECIAL-NAMES. CRT STATUS` buffer pointer.
/// * `crt_status_len` - Byte length of `crt_status_ptr`.
/// * `cob_crt_ptr` - Optional 4-byte `COB-CRT-STATUS` buffer pointer.
///
/// # Safety
///
/// Non-null pointers must be writable for their declared byte lengths.
#[expect(
    unsafe_code,
    reason = "Writes screen special registers into caller-owned COBOL storage."
)]
pub(super) unsafe fn write_special_registers(
    status: CrtStatusCode,
    pos: CursorPosition,
    cursor_reg_ptr: *mut u8,
    cursor_reg_len: usize,
    crt_status_ptr: *mut u8,
    crt_status_len: usize,
    cob_crt_ptr: *mut u8,
) {
    if !cursor_reg_ptr.is_null() && (cursor_reg_len == 4 || cursor_reg_len == 6) {
        // SAFETY: Validated non-null `cursor_reg_ptr` with length 4 or 6.
        let slice = unsafe { core::slice::from_raw_parts_mut(cursor_reg_ptr, cursor_reg_len) };
        let fmt = if cursor_reg_len == 6 {
            CursorFormat::SixDigitLllCcc
        } else {
            CursorFormat::FourDigitLlCc
        };
        let _ignored = fmt.encode(pos, slice);
    }
    if !crt_status_ptr.is_null() && crt_status_len >= 3 {
        // SAFETY: Validated non-null `crt_status_ptr` with length >= 3.
        let slice = unsafe { core::slice::from_raw_parts_mut(crt_status_ptr, crt_status_len) };
        if slice.len() > 4 && slice.iter().all(u8::is_ascii_digit) {
            let digits = status.to_four_ascii_digits();
            slice.fill(b'0');
            for (dst, src) in slice.iter_mut().rev().zip(digits.into_iter().rev()) {
                *dst = src;
            }
        } else {
            let _ignored = status.write_to_register(slice);
        }
    }
    if !cob_crt_ptr.is_null() {
        // SAFETY: `COB-CRT-STATUS` is always a 4-byte `PIC 9(4)` special register.
        let slice = unsafe { core::slice::from_raw_parts_mut(cob_crt_ptr, 4) };
        let _ignored = status.write_to_register(slice);
    }
}

/// Resizes virtual screen dimensions (`CALL "CBL_GC_SET_SCR_SIZE" USING BY VALUE lines BY VALUE cols`).
///
/// # Arguments
///
/// * `lines` - Desired row count (`1..=999`).
/// * `cols` - Desired column count (`1..=999`).
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_SET_SCR_SIZE` C-ABI symbol."
)]
#[unsafe(no_mangle)]
pub extern "C" fn CBL_GC_SET_SCR_SIZE(lines: i32, cols: i32) -> i32 {
    let r = u16::try_from(lines).unwrap_or(24).clamp(1, 999);
    let c = u16::try_from(cols).unwrap_or(80).clamp(1, 999);
    let sr = ScreenRow::try_new(r).unwrap_or(ScreenRow::ONE);
    let sc = ScreenCol::try_new(c).unwrap_or(ScreenCol::ONE);
    with_screen_state_mut(|st| {
        let new_dims = ScreenDimensions::new(sr, sc);
        st.dims = new_dims;
        st.virtual_grid = VirtualGridBackend::new(new_dims);
    });
    0
}

/// Writes 0-based `(row_u8, col_u8)` cursor coordinates into `buf_ptr` (`CALL "CBL_GET_CSR_POS" USING buf`).
///
/// # Arguments
///
/// * `buf_ptr` - 2-byte `(row, col)` output buffer.
///
/// # Safety
///
/// Non-null `buf_ptr` must reference at least 2 writable bytes.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GET_CSR_POS` C-ABI symbol."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_GET_CSR_POS(buf_ptr: *mut u8) -> i32 {
    if buf_ptr.is_null() {
        return -1;
    }
    let pos = with_screen_state(|st| st.cursor);
    // SAFETY: Caller passes at least 2-byte `CURSOR-LOCN-BUFFER`.
    let out = unsafe { core::slice::from_raw_parts_mut(buf_ptr, 2) };
    for r_slot in out.iter_mut().take(1) {
        *r_slot = u8::try_from(pos.row.zero_based_index()).unwrap_or(0);
    }
    for c_slot in out.iter_mut().skip(1).take(1) {
        *c_slot = u8::try_from(pos.col.zero_based_index()).unwrap_or(0);
    }
    0
}

/// Populates the 360-byte `WL-WINDOW-LIST` output buffer for `CBL_GC_WINDOW` mode `"08"`.
///
/// # Arguments
///
/// * `windows` - Active managed windows in z-order (bottom to top).
/// * `list_buf` - 360-byte output buffer (`20 * 9 * 2` bytes).
pub(super) fn write_gc_window_list(windows: &[ManagedGcWindow], list_buf: &mut [u8]) {
    list_buf.fill(0);
    for (depth_0, win) in windows.iter().rev().take(20).enumerate() {
        let depth_i16 = i16::try_from(depth_0 + 1).unwrap_or(1);
        let fields = [
            depth_i16,
            win.number,
            win.start_line,
            win.start_col,
            win.lines,
            win.cols,
            win.fg_color,
            win.bg_color,
            win.flags,
        ];
        for (fi, val) in fields.into_iter().enumerate() {
            for dst in list_buf
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .skip(depth_0 * 9 + fi)
                .take(1)
            {
                *dst = val.to_ne_bytes();
            }
        }
    }
}

/// Executes modes `"01"`..`"07"` on `WP-WINDOW-PARMS` (`16` bytes) for [`CBL_GC_WINDOW`].
///
/// # Arguments
///
/// * `st` - Mutable [`ScreenRuntimeState`].
/// * `mode` - Two-character mode code (`"01"`..`"07"`).
/// * `parm_buf` - Mutable 16-byte `WP-WINDOW-PARMS` slice.
pub(super) fn apply_gc_window_parm_op(
    st: &mut ScreenRuntimeState,
    mode: &str,
    parm_buf: &mut [u8],
) -> i32 {
    let read_i16 = |buf: &[u8], idx: usize| -> i16 {
        buf.as_chunks::<2>()
            .0
            .get(idx)
            .copied()
            .map_or(0, i16::from_ne_bytes)
    };
    let win_num = read_i16(parm_buf, 0);
    let s_line = read_i16(parm_buf, 1);
    let s_col = read_i16(parm_buf, 2);
    let w_lines = read_i16(parm_buf, 3);
    let w_cols = read_i16(parm_buf, 4);
    let fg = read_i16(parm_buf, 5);
    let bg = read_i16(parm_buf, 6);
    let fl = read_i16(parm_buf, 7);

    match mode {
        "01" => {
            let assigned = st.next_win_num;
            st.next_win_num = st.next_win_num.saturating_add(1);
            st.windows.push(ManagedGcWindow {
                number: assigned,
                start_line: s_line.max(1),
                start_col: s_col.max(1),
                lines: w_lines.max(1),
                cols: w_cols.max(1),
                fg_color: fg,
                bg_color: bg,
                flags: fl,
            });
            for num_slot in parm_buf.as_chunks_mut::<2>().0.iter_mut().take(1) {
                *num_slot = assigned.to_ne_bytes();
            }
            let r = u16::try_from(s_line.max(1)).unwrap_or(1).clamp(1, 999);
            let c = u16::try_from(s_col.max(1)).unwrap_or(1).clamp(1, 999);
            let sr = ScreenRow::try_new(r).unwrap_or(ScreenRow::ONE);
            let sc = ScreenCol::try_new(c).unwrap_or(ScreenCol::ONE);
            st.cursor = CursorPosition::new(sr, sc);
            0
        }
        "02" => st
            .windows
            .iter()
            .position(|w| w.number == win_num)
            .map_or(1, |pos| {
                let _ignored = st.windows.remove(pos);
                0
            }),
        "03" => st
            .windows
            .iter_mut()
            .find(|w| w.number == win_num)
            .map_or(1, |w| {
                w.flags = 1;
                0
            }),
        "04" => st
            .windows
            .iter_mut()
            .find(|w| w.number == win_num)
            .map_or(1, |w| {
                w.flags = 0;
                0
            }),
        "05" => st
            .windows
            .iter()
            .position(|w| w.number == win_num)
            .map_or(1, |pos| {
                let w = st.windows.remove(pos);
                st.windows.push(w);
                0
            }),
        "06" => st
            .windows
            .iter()
            .position(|w| w.number == win_num)
            .map_or(1, |pos| {
                let w = st.windows.remove(pos);
                st.windows.insert(0, w);
                0
            }),
        "07" => st
            .windows
            .iter_mut()
            .find(|w| w.number == win_num)
            .map_or(1, |w| {
                w.start_line = s_line.max(1);
                w.start_col = s_col.max(1);
                0
            }),
        _ => 1,
    }
}

/// Executes clean-room window management (`CALL "CBL_GC_WINDOW" USING mode_ptr parms_or_list_ptr`).
///
/// # Arguments
///
/// * `mode_ptr` - 2-byte ASCII operation code (`"01"` new, `"02"` delete, `"03"` hide, `"04"` show, `"05"` top, `"06"` bottom, `"07"` move, `"08"` list).
/// * `parms_ptr` - Pointer to `WP-WINDOW-PARMS` (16 bytes: 8 `i16`s) or `WL-WINDOW-LIST` (`20 * 18 = 360` bytes).
///
/// # Safety
///
/// Non-null `mode_ptr` and `parms_ptr` must point to valid `gcwindow` COBOL structures.
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_WINDOW` C-ABI symbol."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn CBL_GC_WINDOW(mode_ptr: *const u8, parms_ptr: *mut u8) -> i32 {
    if mode_ptr.is_null() || parms_ptr.is_null() {
        return -1;
    }
    // SAFETY: `WP-WINDOW-MODE` is `PIC X(02)`.
    let mode_bytes = unsafe { core::slice::from_raw_parts(mode_ptr, 2) };
    let mode = core::str::from_utf8(mode_bytes).unwrap_or("00");

    with_screen_state_mut(|st| {
        if mode == "08" {
            // SAFETY: `WL-WINDOW-LIST` is `20 * 9 * 2 = 360` bytes.
            let list_buf = unsafe { core::slice::from_raw_parts_mut(parms_ptr, 360) };
            write_gc_window_list(&st.windows, list_buf);
            return 0;
        }
        // SAFETY: `WP-WINDOW-PARMS` is `8 * 2 = 16` bytes (`8` native `COMP-5` `i16`s).
        let parm_buf = unsafe { core::slice::from_raw_parts_mut(parms_ptr, 16) };
        apply_gc_window_parm_op(st, mode, parm_buf)
    })
}
