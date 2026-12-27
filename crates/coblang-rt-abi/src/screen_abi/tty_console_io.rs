//! Cohesive `tty_console_io` submodule for `screen_abi`.

use super::{ESCAPE_SEQ_POLL_MS, LiveAnsiBackend, RtCoord, SCREEN_STATE, ScreenRuntimeState};

#[cfg(any(unix, target_os = "wasi"))]
use super::{POLLIN_MASK, PollFd};

#[cfg(windows)]
use super::win32_console;

#[cfg(any(unix, target_os = "wasi"))]
#[cfg(unix)]
use crate::screen_abi::isatty;

#[cfg(any(unix, target_os = "wasi"))]
use crate::screen_abi::poll;

#[cfg(any(unix, target_os = "wasi"))]
use crate::screen_abi::read;

use coblang_common::Result;

use coblang_screen::{
    CellStyle, ColSpec, CursorPosition, CursorVisibility, KeyEvent, LineSpec, MouseButtonMask,
    ScreenAttrFlags, ScreenCol, ScreenDimensions, ScreenRow, TerminalBackend, VirtualGridBackend,
    decode_mouse_escape_packet,
};

use std::collections::{BTreeMap, VecDeque};

use std::io::Write as _;

use std::sync::Mutex;

impl RtCoord {
    /// Decodes `(kind, val)` (`0=Omitted, 1=Absolute/Zero, 2=Plus, 3=Minus`).
    ///
    /// # Arguments
    ///
    /// * `kind` - Coordinate mode discriminant (`0..=3`).
    /// * `val` - Coordinate value or relative delta.
    pub(super) fn decode(kind: u32, val: i64) -> Self {
        match kind {
            1 => {
                if val <= 0 {
                    Self::Zero
                } else {
                    Self::Absolute(u16::try_from(val).unwrap_or(999).min(999))
                }
            }
            2 => Self::Plus(u16::try_from(val.max(0)).unwrap_or(0)),
            3 => Self::Minus(u16::try_from(val.max(0)).unwrap_or(0)),
            _ => Self::Omitted,
        }
    }

    /// Converts to [`LineSpec`].
    pub(super) fn to_line_spec(self) -> LineSpec {
        match self {
            Self::Omitted => LineSpec::Omitted,
            Self::Zero => LineSpec::Zero,
            Self::Absolute(r) => {
                LineSpec::Absolute(ScreenRow::try_new(r).unwrap_or(ScreenRow::ONE))
            }
            Self::Plus(d) => LineSpec::RelativePlus(d),
            Self::Minus(d) => LineSpec::RelativeMinus(d),
        }
    }

    /// Converts to [`ColSpec`].
    pub(super) fn to_col_spec(self) -> ColSpec {
        match self {
            Self::Omitted => ColSpec::Omitted,
            Self::Zero => ColSpec::Zero,
            Self::Absolute(c) => ColSpec::Absolute(ScreenCol::try_new(c).unwrap_or(ScreenCol::ONE)),
            Self::Plus(d) => ColSpec::RelativePlus(d),
            Self::Minus(d) => ColSpec::RelativeMinus(d),
        }
    }
}

impl ScreenRuntimeState {
    /// Constructs a fresh `24x80` [`ScreenRuntimeState`].
    pub(super) fn new() -> Self {
        Self {
            dims: ScreenDimensions::STANDARD_24X80,
            cursor: CursorPosition::HOME,
            attr_overrides: BTreeMap::new(),
            staged: Vec::new(),
            stdin_fd: 0,
            stdout_fd: 1,
            stdin_lookahead: VecDeque::new(),
            injected_keys: VecDeque::new(),
            captured_ansi: Vec::new(),
            virtual_grid: VirtualGridBackend::new_24x80(),
            windows: Vec::new(),
            next_win_num: 1,
        }
    }
}

/// Returns the lazily initialized process-wide [`SCREEN_STATE`] mutex.
pub(super) fn screen_state_mutex() -> &'static Mutex<ScreenRuntimeState> {
    SCREEN_STATE.get_or_init(|| Mutex::new(ScreenRuntimeState::new()))
}

/// Executes `f` with shared access to [`SCREEN_STATE`].
///
/// # Arguments
///
/// * `f` - Closure inspecting [`ScreenRuntimeState`].
pub(super) fn with_screen_state<R>(f: impl FnOnce(&ScreenRuntimeState) -> R) -> R {
    let guard = screen_state_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&guard)
}

/// Executes `f` with exclusive access to [`SCREEN_STATE`].
///
/// # Arguments
///
/// * `f` - Closure mutating [`ScreenRuntimeState`].
pub(super) fn with_screen_state_mut<R>(f: impl FnOnce(&mut ScreenRuntimeState) -> R) -> R {
    let mut guard = screen_state_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

/// Resets screen state (called on teardown / unit tests).
pub fn reset_screen_runtime_state() {
    with_screen_state_mut(|st| *st = ScreenRuntimeState::new());
}

/// Queues synthetic [`KeyEvent`]s for deterministic non-PTY unit tests.
///
/// # Arguments
///
/// * `keys` - Ordered keystrokes to feed to subsequent `ACCEPT` calls.
pub fn push_test_screen_keys(keys: impl IntoIterator<Item = KeyEvent>) {
    with_screen_state_mut(|st| st.injected_keys.extend(keys));
}

/// Queues raw VT100/ASCII stdin lookahead bytes for escape-decoder unit tests.
///
/// # Arguments
///
/// * `bytes` - Raw bytes fed directly to the live escape/keystroke decoder.
pub fn push_test_stdin_bytes(bytes: impl IntoIterator<Item = u8>) {
    with_screen_state_mut(|st| st.stdin_lookahead.extend(bytes));
}

/// Overrides the `(stdin_fd, stdout_fd)` descriptors checked for live input/TTY detection in unit tests.
///
/// # Arguments
///
/// * `stdin_fd` - Input file descriptor (`0` restores `STDIN_FILENO`).
/// * `stdout_fd` - Output TTY probe descriptor (`1` restores `STDOUT_FILENO`).
pub fn set_test_stdio_fds(stdin_fd: core::ffi::c_int, stdout_fd: core::ffi::c_int) {
    with_screen_state_mut(|st| {
        st.stdin_fd = stdin_fd;
        st.stdout_fd = stdout_fd;
    });
}

/// Returns the active UTF-8 text framebuffer snapshot (`24x80` newline-delimited rows) of the screen engine.
#[must_use]
pub fn current_screen_snapshot_utf8() -> String {
    with_screen_state(|st| st.virtual_grid.snapshot())
}

impl LiveAnsiBackend<'_> {
    /// Writes raw ANSI bytes to `capture` and (when on a TTY) `std::io::stdout()`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Raw VT100 escape/character bytes to emit.
    pub(super) fn emit_bytes(&mut self, bytes: &[u8]) {
        self.capture.extend_from_slice(bytes);
        if self.write_stdout {
            let _ignored = crate::rt_pal::rt_stdout().write_all(bytes);
        }
    }

    /// Writes `text` at `pos` with `style` infallibly, returning the resulting [`CursorPosition`].
    ///
    /// # Arguments
    ///
    /// * `pos` - Starting [`CursorPosition`].
    /// * `text` - Printable text span.
    /// * `style` - Cell color/attribute [`CellStyle`].
    pub(super) fn write_span_pos(
        &mut self,
        pos: CursorPosition,
        text: &str,
        style: CellStyle,
    ) -> CursorPosition {
        let clamped = pos.clamp_to(self.dims);
        let cols_usize = self.dims.cols.get() as usize;
        let avail = cols_usize.saturating_sub(clamped.col.zero_based_index());
        let sgr = format_sgr(style);
        let mut out = format!("\x1b[{};{}H{sgr}", clamped.row.get(), clamped.col.get());
        let mut written = 0_usize;
        for ch in text.chars().take(avail) {
            out.push(if ch < ' ' { ' ' } else { ch });
            written = written.saturating_add(1);
        }
        out.push_str("\x1b[0m");
        self.emit_bytes(out.as_bytes());
        let _ignored = self.grid.write_span(clamped, text, style);
        let advance = u16::try_from(written).unwrap_or(u16::MAX);
        let next_col = clamped.col.advance_clamped(advance, self.dims.cols);
        let next_pos = CursorPosition::new(clamped.row, next_col);
        self.cursor = next_pos;
        next_pos
    }
}

impl TerminalBackend for LiveAnsiBackend<'_> {
    /// Returns the configured [`ScreenDimensions`].
    fn dimensions(&self) -> ScreenDimensions {
        self.dims
    }

    /// Returns the active [`CursorPosition`].
    fn cursor(&self) -> CursorPosition {
        self.cursor
    }

    /// Returns the active [`CursorVisibility`].
    fn cursor_visibility(&self) -> CursorVisibility {
        self.visibility
    }

    /// Moves the VT100 cursor to `pos` (`CSI row;col H`).
    ///
    /// # Arguments
    ///
    /// * `pos` - Target 1-based [`CursorPosition`].
    fn set_cursor(&mut self, pos: CursorPosition) -> Result<()> {
        let clamped = pos.clamp_to(self.dims);
        let seq = format!("\x1b[{};{}H", clamped.row.get(), clamped.col.get());
        self.emit_bytes(seq.as_bytes());
        let _ignored = self.grid.set_cursor(clamped);
        self.cursor = clamped;
        Ok(())
    }

    /// Toggles DECCTCEM cursor visibility (`CSI ?25l` / `CSI ?25h`).
    ///
    /// # Arguments
    ///
    /// * `visibility` - Desired [`CursorVisibility`].
    fn set_cursor_visibility(&mut self, visibility: CursorVisibility) -> Result<()> {
        self.visibility = visibility;
        let _ignored = self.grid.set_cursor_visibility(visibility);
        let seq = match visibility {
            CursorVisibility::Hidden => "\x1b[?25l",
            CursorVisibility::Normal | CursorVisibility::High => "\x1b[?25h",
        };
        self.emit_bytes(seq.as_bytes());
        Ok(())
    }

    /// Clears the entire screen with `style` and homes the cursor (`CSI 2J CSI 1;1H`).
    ///
    /// # Arguments
    ///
    /// * `style` - Background/attribute [`CellStyle`] for cleared cells.
    fn clear_screen(&mut self, style: CellStyle) -> Result<()> {
        let sgr = format_sgr(style);
        let seq = format!("{sgr}\x1b[2J\x1b[1;1H");
        self.emit_bytes(seq.as_bytes());
        let _ignored = self.grid.clear_screen(style);
        self.cursor = CursorPosition::HOME;
        Ok(())
    }

    /// Clears all columns of `row` with `style` (`CSI 2K`).
    ///
    /// # Arguments
    ///
    /// * `row` - Target 1-based [`ScreenRow`].
    /// * `style` - Background/attribute [`CellStyle`].
    fn clear_line(&mut self, row: ScreenRow, style: CellStyle) -> Result<()> {
        let clamped_row = row.clamp_max(self.dims.rows);
        let sgr = format_sgr(style);
        let seq = format!("{sgr}\x1b[{};1H\x1b[2K", clamped_row.get());
        self.emit_bytes(seq.as_bytes());
        let _ignored = self.grid.clear_line(clamped_row, style);
        self.cursor = CursorPosition::new(clamped_row, ScreenCol::ONE);
        Ok(())
    }

    /// Erases from `pos` through the end of `pos.row` (`CSI 0K`).
    ///
    /// # Arguments
    ///
    /// * `pos` - Starting [`CursorPosition`].
    /// * `style` - Background/attribute [`CellStyle`].
    fn erase_to_end_of_line(&mut self, pos: CursorPosition, style: CellStyle) -> Result<()> {
        let clamped = pos.clamp_to(self.dims);
        let sgr = format_sgr(style);
        let seq = format!(
            "{sgr}\x1b[{};{}H\x1b[0K",
            clamped.row.get(),
            clamped.col.get()
        );
        self.emit_bytes(seq.as_bytes());
        let _ignored = self.grid.erase_to_end_of_line(clamped, style);
        self.cursor = clamped;
        Ok(())
    }

    /// Erases from `pos` through the bottom-right corner (`CSI 0J`).
    ///
    /// # Arguments
    ///
    /// * `pos` - Starting [`CursorPosition`].
    /// * `style` - Background/attribute [`CellStyle`].
    fn erase_to_end_of_screen(&mut self, pos: CursorPosition, style: CellStyle) -> Result<()> {
        let clamped = pos.clamp_to(self.dims);
        let sgr = format_sgr(style);
        let seq = format!(
            "{sgr}\x1b[{};{}H\x1b[0J",
            clamped.row.get(),
            clamped.col.get()
        );
        self.emit_bytes(seq.as_bytes());
        let _ignored = self.grid.erase_to_end_of_screen(clamped, style);
        self.cursor = clamped;
        Ok(())
    }

    /// Emits ASCII `BEL` (`0x07`).
    fn ring_bell(&mut self) -> Result<()> {
        self.emit_bytes(&[0x07]);
        Ok(())
    }

    /// Writes `text` at `pos` with `style`, returning the resulting [`CursorPosition`].
    ///
    /// # Arguments
    ///
    /// * `pos` - Starting [`CursorPosition`].
    /// * `text` - Printable text span.
    /// * `style` - Cell color/attribute [`CellStyle`].
    fn write_span(
        &mut self,
        pos: CursorPosition,
        text: &str,
        style: CellStyle,
    ) -> Result<CursorPosition> {
        Ok(self.write_span_pos(pos, text, style))
    }

    /// Flushes `stdout` when connected to a TTY.
    fn flush(&mut self) -> Result<()> {
        if self.write_stdout {
            let _ignored = crate::rt_pal::rt_stdout().flush();
        }
        Ok(())
    }

    /// Unused direct key reader (`read_live_key_event` handles raw TTY input).
    fn read_key(&mut self) -> Result<KeyEvent> {
        Ok(KeyEvent::Eof)
    }
}

/// Formats ANSI SGR parameters for `style`.
///
/// # Arguments
///
/// * `style` - Cell color/attribute [`CellStyle`].
pub(super) fn format_sgr(style: CellStyle) -> String {
    let mut codes = String::from("\x1b[0");
    if style.attrs.contains(ScreenAttrFlags::HIGHLIGHT) {
        codes.push_str(";1");
    } else if style.attrs.contains(ScreenAttrFlags::LOWLIGHT) {
        codes.push_str(";2");
    }
    if style.attrs.contains(ScreenAttrFlags::UNDERLINE) {
        codes.push_str(";4");
    }
    if style.attrs.contains(ScreenAttrFlags::BLINK) {
        codes.push_str(";5");
    }
    if style.attrs.contains(ScreenAttrFlags::REVERSE_VIDEO) {
        codes.push_str(";7");
    }
    if style.attrs.contains(ScreenAttrFlags::OVERLINE) {
        codes.push_str(";53");
    }
    if let Some(fg) = style.fg {
        let c = fg.ansi_fg_sgr();
        codes.push(';');
        codes.push_str(&c.to_string());
    }
    if let Some(bg) = style.bg {
        let c = bg.ansi_bg_sgr();
        codes.push(';');
        codes.push_str(&c.to_string());
    }
    codes.push('m');
    codes
}

/// Returns `true` if `fd` is a live POSIX TTY.
///
/// # Arguments
///
/// * `fd` - File descriptor (`0` stdin, `1` stdout).
#[must_use]
#[cfg_attr(
    any(unix, windows),
    expect(
        unsafe_code,
        reason = "Audited `isatty` call on standard file descriptor."
    )
)]
#[cfg_attr(
    not(any(unix, windows)),
    expect(
        clippy::missing_const_for_fn,
        reason = "POSIX `isatty` and Win32 `_isatty` syscalls prevent `const fn`."
    )
)]
pub fn fd_is_tty(fd: i32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: `isatty` is safe for any integer file descriptor.
        (unsafe { isatty(fd) }) != 0
    }
    #[cfg(windows)]
    {
        win32_console::ensure_vt_output_with(&win32_console::Kernel32ScreenIoBackend);
        fd >= 0
            && crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| {
                // SAFETY: `_isatty` returns `0` cleanly with UCRT invalid-parameter fastfail suppressed.
                unsafe { win32_console::_isatty(fd) != 0 }
            })
    }
    #[cfg(not(any(unix, windows)))]
    {
        _ = fd;
        false
    }
}

/// Returns `true` when live VT100 escape sequences and ASCII `BEL` bytes should be written to `stdout`
/// (either `stdout_fd` or `stdin_fd` is an OS TTY, or `COBLANG_HEADLESS_PTY` is active).
///
/// # Arguments
///
/// * `stdout_fd` - Output file descriptor (`1` by default).
/// * `stdin_fd` - Input file descriptor (`0` by default).
#[must_use]
pub fn should_write_live_tty(stdout_fd: i32, stdin_fd: i32) -> bool {
    #[cfg(target_family = "wasm")]
    let wasi_term_active = crate::rt_pal::rt_env_var("TERM")
        .is_some_and(|t| !t.trim().is_empty() && !t.trim().eq_ignore_ascii_case("dumb"));
    #[cfg(not(target_family = "wasm"))]
    let wasi_term_active = false;

    fd_is_tty(stdout_fd)
        || fd_is_tty(stdin_fd)
        || crate::rt_pal::rt_env_is_set("COBLANG_HEADLESS_PTY")
        || wasi_term_active
}

/// Polls `stdin_fd` (`0` by default) for up to `timeout_ms` (`-1` = block indefinitely) and reads 1 byte.
///
/// # Arguments
///
/// * `stdin_fd` - Input file descriptor to poll.
/// * `lookahead` - Buffered lookahead bytes from prior CRLF/escape probes.
/// * `timeout_ms` - Timeout in milliseconds (`-1` = infinite).
#[doc(hidden)]
#[cfg_attr(
    any(unix, target_os = "wasi"),
    expect(
        unsafe_code,
        reason = "Audited POSIX/WASI `poll` + `read` on `stdin_fd`."
    )
)]
pub fn poll_stdin_byte(
    stdin_fd: core::ffi::c_int,
    lookahead: &mut VecDeque<u8>,
    timeout_ms: i32,
) -> Option<Result<u8>> {
    if let Some(b) = lookahead.pop_front() {
        return Some(Ok(b));
    }
    if crate::wasm_host_abi::is_virtual_stdio_enabled()
        && let Some(b) = crate::wasm_host_abi::pop_virtual_stdin_byte()
    {
        return Some(Ok(b));
    }
    #[cfg(any(unix, target_os = "wasi"))]
    {
        if timeout_ms >= 0 {
            let mut pfd = PollFd {
                fd: stdin_fd,
                events: POLLIN_MASK,
                revents: 0,
            };
            // SAFETY: `pfd` is a valid single-element stack struct.
            let rc = unsafe { poll(&raw mut pfd, 1, timeout_ms) };
            if rc <= 0 {
                return None;
            }
        }
        #[cfg(unix)]
        {
            let mut byte = 0_u8;
            // SAFETY: `byte` is a valid 1-byte stack destination.
            let n = unsafe { read(stdin_fd, (&raw mut byte).cast(), 1) };
            if n <= 0 {
                return Some(Err(coblang_common::CoblangError::ScreenBackend {
                    message: String::from("read(stdin) EOF"),
                }));
            }
            Some(Ok(byte))
        }
        #[cfg(target_os = "wasi")]
        {
            let mut chunk = [0_u8; 64];
            // SAFETY: `chunk` is a valid 64-byte stack destination; draining up to 64 bytes
            // ensures Wasmtime `-S threads=y` synchronous `Stdin` `BufReader` never hides
            // multi-byte VT100 escape sequences from subsequent `poll_oneoff` calls.
            let n = unsafe { read(stdin_fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            let Ok(count) = usize::try_from(n) else {
                return Some(Err(coblang_common::CoblangError::ScreenBackend {
                    message: String::from("read(stdin) error"),
                }));
            };
            let Some((&first, rest)) = chunk.get(..count).and_then(<[u8]>::split_first) else {
                return Some(Err(coblang_common::CoblangError::ScreenBackend {
                    message: String::from("read(stdin) EOF"),
                }));
            };
            lookahead.extend(rest.iter().copied());
            Some(Ok(first))
        }
    }
    #[cfg(windows)]
    {
        win32_console::poll_stdin_byte_with(
            stdin_fd,
            timeout_ms,
            &win32_console::Kernel32ScreenIoBackend,
        )
    }
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        crate::rt_pal::ensure_wasi_pal_initialized();
        if crate::wasi_pal::has_preopened_host_dir() {
            if timeout_ms >= 0 && !crate::wasi_pal::poll_fd_read_ready(stdin_fd, timeout_ms) {
                return None;
            }
            let mut chunk = [0_u8; 64];
            let Ok(count) = crate::wasi_pal::wasi_fd_read(stdin_fd, &mut chunk) else {
                return Some(Err(coblang_common::CoblangError::ScreenBackend {
                    message: String::from("read(stdin) error"),
                }));
            };
            let Some((&first, rest)) = chunk.get(..count).and_then(<[u8]>::split_first) else {
                return Some(Err(coblang_common::CoblangError::ScreenBackend {
                    message: String::from("read(stdin) EOF"),
                }));
            };
            lookahead.extend(rest.iter().copied());
            return Some(Ok(first));
        }
        if let Some(b) = crate::wasm_host_abi::pop_virtual_stdin_byte() {
            return Some(Ok(b));
        }
        None
    }
    #[cfg(not(any(
        unix,
        windows,
        target_os = "wasi",
        all(target_family = "wasm", target_os = "unknown")
    )))]
    {
        let _ignored = core::hint::black_box(&((stdin_fd, timeout_ms)));
        if let Some(b) = crate::wasm_host_abi::pop_virtual_stdin_byte() {
            return Some(Ok(b));
        }
        None
    }
}

/// Emits an ANSI `DSR` (`\x1b[6n`) cursor-ready notification on `stdout` when running under the
/// headless PTY harness (`COBLANG_HEADLESS_PTY`) and `stdin_fd` has no unread bytes queued.
///
/// # Arguments
///
/// * `stdin_fd` - Input file descriptor.
/// * `lookahead` - Buffered raw stdin lookahead bytes.
pub fn notify_headless_pty_accept_ready(stdin_fd: core::ffi::c_int, lookahead: &mut VecDeque<u8>) {
    if !lookahead.is_empty() || !crate::rt_pal::rt_env_is_set("COBLANG_HEADLESS_PTY") {
        return;
    }
    if let Some(Ok(prefetched)) = poll_stdin_byte(stdin_fd, lookahead, 0) {
        lookahead.push_back(prefetched);
        return;
    }
    let mut out = crate::rt_pal::rt_stdout();
    let _ignored = out.write_all(b"\x1b[6n");
    let _ignored = out.flush();
}

/// Reads a single [`KeyEvent`] from `injected` or `stdin_fd` honoring `timeout_ms`.
///
/// # Arguments
///
/// * `stdin_fd` - Input file descriptor.
/// * `injected` - Queue of synthetic test [`KeyEvent`]s.
/// * `lookahead` - Buffered raw stdin lookahead bytes.
/// * `timeout_ms` - Optional timeout in milliseconds.
/// * `emit_ready` - `true` on the initial keystroke of an `ACCEPT` operation so `\x1b[6n` is emitted at most once per `ACCEPT`.
pub(super) fn read_live_key_event(
    stdin_fd: core::ffi::c_int,
    injected: &mut VecDeque<KeyEvent>,
    lookahead: &mut VecDeque<u8>,
    timeout_ms: Option<u32>,
    emit_ready: bool,
) -> KeyEvent {
    if let Some(k) = injected.pop_front() {
        return k;
    }
    if emit_ready {
        notify_headless_pty_accept_ready(stdin_fd, lookahead);
    }
    let poll_ms = timeout_ms.map_or(-1, |ms| i32::try_from(ms).unwrap_or(i32::MAX));
    let first = match poll_stdin_byte(stdin_fd, lookahead, poll_ms) {
        None => return KeyEvent::Timeout,
        Some(Err(_)) => return KeyEvent::Eof,
        Some(Ok(b)) => b,
    };
    match first {
        0x0D => {
            // Non-blocking 0ms check for optional LF (CRLF) so single CR on a PTY never blocks.
            if let Some(Ok(next)) = poll_stdin_byte(stdin_fd, lookahead, 0)
                && next != 0x0A
            {
                lookahead.push_back(next);
            }
            KeyEvent::Enter
        }
        0x0A => KeyEvent::Enter,
        0x09 => KeyEvent::Tab,
        0x08 | 0x7F => KeyEvent::Backspace,
        0x04 => KeyEvent::Eof,
        0x1B => decode_live_escape(stdin_fd, lookahead),
        b if b < 0x20 => KeyEvent::Char(' '),
        b => KeyEvent::Char(char::from(b)),
    }
}

/// Disambiguates bare `ESC` ([`ESCAPE_SEQ_POLL_MS`] poll window) from VT100 CSI / SS3 / Alt+key sequences.
///
/// # Arguments
///
/// * `stdin_fd` - Input file descriptor.
/// * `lookahead` - Buffered raw stdin lookahead bytes.
pub(super) fn decode_live_escape(
    stdin_fd: core::ffi::c_int,
    lookahead: &mut VecDeque<u8>,
) -> KeyEvent {
    let Some(Ok(second)) = poll_stdin_byte(stdin_fd, lookahead, ESCAPE_SEQ_POLL_MS) else {
        return KeyEvent::Escape;
    };
    match second {
        b'[' => decode_live_csi(stdin_fd, lookahead),
        b'O' => {
            let Some(Ok(third)) = poll_stdin_byte(stdin_fd, lookahead, ESCAPE_SEQ_POLL_MS) else {
                return KeyEvent::Escape;
            };
            match third {
                b'P'..=b'S' => KeyEvent::Function(third - b'P' + 1),
                b'H' => KeyEvent::Home,
                b'F' => KeyEvent::End,
                b'A' => KeyEvent::Up,
                b'B' => KeyEvent::Down,
                b'C' => KeyEvent::Right,
                b'D' => KeyEvent::Left,
                _ => KeyEvent::Escape,
            }
        }
        b'b' | b'B' => KeyEvent::AltLeft,
        b'f' | b'F' => KeyEvent::AltRight,
        b'd' | b'D' | 0x7F => KeyEvent::AltDelete,
        _ => KeyEvent::Escape,
    }
}

/// Decodes `ESC [ ...` CSI escape sequences from `stdin_fd`.
///
/// # Arguments
///
/// * `stdin_fd` - Input file descriptor.
/// * `lookahead` - Buffered raw stdin lookahead bytes.
pub(super) fn decode_live_csi(
    stdin_fd: core::ffi::c_int,
    lookahead: &mut VecDeque<u8>,
) -> KeyEvent {
    let Some(Ok(head)) = poll_stdin_byte(stdin_fd, lookahead, ESCAPE_SEQ_POLL_MS) else {
        return KeyEvent::Escape;
    };
    match head {
        b'A' => KeyEvent::Up,
        b'B' => KeyEvent::Down,
        b'C' => KeyEvent::Right,
        b'D' => KeyEvent::Left,
        b'H' => KeyEvent::Home,
        b'F' => KeyEvent::End,
        b'Z' => KeyEvent::BackTab,
        b'<' => decode_live_sgr1006_mouse(stdin_fd, lookahead),
        b'M' => decode_live_x10_mouse(stdin_fd, lookahead),
        b'[' => {
            let Some(Ok(f)) = poll_stdin_byte(stdin_fd, lookahead, ESCAPE_SEQ_POLL_MS) else {
                return KeyEvent::Escape;
            };
            if (b'A'..=b'E').contains(&f) {
                KeyEvent::Function(f - b'A' + 1)
            } else {
                KeyEvent::Escape
            }
        }
        d if d.is_ascii_digit() => {
            let mut p1 = u16::from(d - b'0');
            let mut p2: Option<u16> = None;
            let final_b = loop {
                let Some(Ok(b)) = poll_stdin_byte(stdin_fd, lookahead, ESCAPE_SEQ_POLL_MS) else {
                    return KeyEvent::Escape;
                };
                if b.is_ascii_digit() {
                    let dig = u16::from(b - b'0');
                    if let Some(m) = p2.as_mut() {
                        *m = m.saturating_mul(10).saturating_add(dig);
                    } else {
                        p1 = p1.saturating_mul(10).saturating_add(dig);
                    }
                } else if b == b';' {
                    p2 = Some(0);
                } else {
                    break b;
                }
            };
            let is_alt = p2 == Some(3);
            match final_b {
                b'C' if is_alt => KeyEvent::AltRight,
                b'D' if is_alt => KeyEvent::AltLeft,
                b'~' => match p1 {
                    1 | 7 => KeyEvent::Home,
                    2 => KeyEvent::Insert,
                    3 if is_alt => KeyEvent::AltDelete,
                    3 => KeyEvent::Delete,
                    4 | 8 => KeyEvent::End,
                    5 => KeyEvent::PageUp,
                    6 => KeyEvent::PageDown,
                    11..=15 => KeyEvent::Function(u8::try_from(p1 - 10).unwrap_or(1)),
                    17..=21 => KeyEvent::Function(u8::try_from(p1 - 11).unwrap_or(6)),
                    23..=24 => KeyEvent::Function(u8::try_from(p1 - 12).unwrap_or(11)),
                    _ => KeyEvent::Escape,
                },
                _ => KeyEvent::Escape,
            }
        }
        _ => KeyEvent::Escape,
    }
}

/// Queries `COB_MOUSE_FLAGS` from the active process environment (`DISABLED` when unset).
pub(super) fn active_live_mouse_mask() -> MouseButtonMask {
    crate::rt_pal::rt_env_var("COB_MOUSE_FLAGS").map_or(MouseButtonMask::DISABLED, |raw| {
        MouseButtonMask::from_env_str(&raw)
    })
}

/// Decodes an SGR-1006 `\x1b[<btn;col;rowM`/`m` mouse packet from `stdin_fd` when `COB_MOUSE_FLAGS` is active.
///
/// # Arguments
///
/// * `stdin_fd` - Input file descriptor.
/// * `lookahead` - Buffered raw stdin lookahead bytes.
pub(super) fn decode_live_sgr1006_mouse(
    stdin_fd: core::ffi::c_int,
    lookahead: &mut VecDeque<u8>,
) -> KeyEvent {
    let mut pkt = vec![0x1B, b'[', b'<'];
    for _ in 0..32 {
        let Some(Ok(b)) = poll_stdin_byte(stdin_fd, lookahead, ESCAPE_SEQ_POLL_MS) else {
            break;
        };
        pkt.push(b);
        if b == b'M' || b == b'm' {
            break;
        }
    }
    let mask = active_live_mouse_mask();
    decode_mouse_escape_packet(&pkt, mask).map_or(KeyEvent::Escape, |ev| KeyEvent::Mouse {
        position: ev.position,
        status: ev.action.crt_status_code(),
    })
}

/// Decodes an X10 `\x1b[M<cb><cx><cy>` mouse packet from `stdin_fd` when `COB_MOUSE_FLAGS` is active.
///
/// # Arguments
///
/// * `stdin_fd` - Input file descriptor.
/// * `lookahead` - Buffered raw stdin lookahead bytes.
pub(super) fn decode_live_x10_mouse(
    stdin_fd: core::ffi::c_int,
    lookahead: &mut VecDeque<u8>,
) -> KeyEvent {
    let mut pkt = vec![0x1B, b'[', b'M'];
    for _ in 0..3 {
        if let Some(Ok(b)) = poll_stdin_byte(stdin_fd, lookahead, ESCAPE_SEQ_POLL_MS) {
            pkt.push(b);
        }
    }
    let mask = active_live_mouse_mask();
    decode_mouse_escape_packet(&pkt, mask).map_or(KeyEvent::Escape, |ev| KeyEvent::Mouse {
        position: ev.position,
        status: ev.action.crt_status_code(),
    })
}

/// Clears the item staging list prior to a `DISPLAY` or `ACCEPT` screen statement.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M19 Screen Engine."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_screen_begin_stmt() {
    with_screen_state_mut(|st| st.staged.clear());
}

/// Applies `SET <screen_id> ATTRIBUTE on_bits / off_bits` persistent overrides.
///
/// # Arguments
///
/// * `screen_id` - Target screen ID.
/// * `on_bits` - `ScreenAttrFlags` bits turned `ON`.
/// * `off_bits` - `ScreenAttrFlags` bits turned `OFF`.
#[expect(
    unsafe_code,
    reason = "Audited `#[unsafe(no_mangle)]` C-ABI entrypoint for M19 `SET ... ATTRIBUTE`."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_screen_set_attr(screen_id: u32, on_bits: u32, off_bits: u32) {
    with_screen_state_mut(|st| {
        let entry = st.attr_overrides.entry(screen_id).or_insert((0, 0));
        entry.0 = (entry.0 | on_bits) & !off_bits;
        entry.1 = (entry.1 | off_bits) & !on_bits;
    });
}
