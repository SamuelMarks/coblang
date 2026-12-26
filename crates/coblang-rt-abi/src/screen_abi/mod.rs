//! Audited C-ABI entrypoints (`libcoblang_rt`) for Milestone M19 `SCREEN SECTION` TUI,
//! extended `DISPLAY`/`ACCEPT`, `SET ... ATTRIBUTE`, `CBL_GC_WINDOW`, `CBL_GC_SET_SCR_SIZE`, and `CBL_GET_CSR_POS`.

#![deny(clippy::indexing_slicing)]

#[cfg(windows)]
/// Audited Win32 Console, Pipe, & UCRT bindings enabling VT100 output and raw key polling on Windows.
mod win32_console {
    use core::ffi::{c_int, c_uint, c_void};

    /// `STD_INPUT_HANDLE` (`(DWORD)-10`).
    pub(super) const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;
    /// `STD_OUTPUT_HANDLE` (`(DWORD)-11`).
    pub(super) const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
    /// `ENABLE_VIRTUAL_TERMINAL_PROCESSING` (`0x0004`).
    pub(super) const ENABLE_VT_OUTPUT: u32 = 0x0004;
    /// `ENABLE_VIRTUAL_TERMINAL_INPUT` (`0x0200`).
    pub(super) const ENABLE_VT_INPUT: u32 = 0x0200;
    /// `WAIT_OBJECT_0` (`0x0000_0000`).
    pub(super) const WAIT_OBJECT_0: u32 = 0x0000_0000;
    /// `INFINITE` (`0xFFFF_FFFF`).
    pub(super) const INFINITE: u32 = 0xFFFF_FFFF;
    /// `FILE_TYPE_PIPE` (`0x0003`).
    pub(super) const FILE_TYPE_PIPE: u32 = 0x0003;
    /// UCRT `_O_BINARY` (`0x8000`) translation mode preventing `\r`-lookahead blocking on `stdin` pipes.
    pub(super) const O_BINARY: c_int = 0x8000;

    #[expect(
        unsafe_code,
        reason = "Audited `kernel32` Console VT, `GetFileType`, `PeekNamedPipe`, and `WaitForSingleObject` declarations."
    )]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Retrieves a standard console/pipe handle.
        ///
        /// # Arguments
        ///
        /// * `nStdHandle` - Standard handle constant (`STD_INPUT_HANDLE` / `STD_OUTPUT_HANDLE`).
        pub(super) fn GetStdHandle(nStdHandle: u32) -> *mut c_void;
        /// Queries console input/output mode flags (`0` if not a console).
        ///
        /// # Arguments
        ///
        /// * `hConsoleHandle` - Console handle.
        /// * `lpMode` - Output console mode bitmask slot.
        pub(super) fn GetConsoleMode(hConsoleHandle: *mut c_void, lpMode: *mut u32) -> i32;
        /// Sets console input/output mode flags.
        ///
        /// # Arguments
        ///
        /// * `hConsoleHandle` - Console handle.
        /// * `dwMode` - Desired console mode bitmask.
        pub(super) fn SetConsoleMode(hConsoleHandle: *mut c_void, dwMode: u32) -> i32;
        /// Waits for `hHandle` to become signaled for up to `dwMilliseconds`.
        ///
        /// # Arguments
        ///
        /// * `hHandle` - Waitable Win32 handle.
        /// * `dwMilliseconds` - Timeout in milliseconds (`INFINITE` for unbounded).
        pub(super) fn WaitForSingleObject(hHandle: *mut c_void, dwMilliseconds: u32) -> u32;
        /// Queries the Win32 file object category (`FILE_TYPE_CHAR`, `FILE_TYPE_PIPE`, `FILE_TYPE_DISK`).
        ///
        /// # Arguments
        ///
        /// * `hFile` - Open Win32 handle.
        pub(super) fn GetFileType(hFile: *mut c_void) -> u32;
        /// Peeks queued byte count on an anonymous or named Win32 pipe (`0` on broken pipe / error).
        ///
        /// # Arguments
        ///
        /// * `hNamedPipe` - Open pipe read handle.
        /// * `lpBuffer` - Optional peek buffer (`null`).
        /// * `nBufferSize` - Peek buffer capacity (`0`).
        /// * `lpBytesRead` - Optional bytes-peeked output (`null`).
        /// * `lpTotalBytesAvail` - Output total queued bytes available.
        /// * `lpBytesLeftThisMessage` - Optional message bytes output (`null`).
        pub(super) fn PeekNamedPipe(
            hNamedPipe: *mut c_void,
            lpBuffer: *mut c_void,
            nBufferSize: u32,
            lpBytesRead: *mut u32,
            lpTotalBytesAvail: *mut u32,
            lpBytesLeftThisMessage: *mut u32,
        ) -> i32;
    }

    #[expect(
        unsafe_code,
        reason = "Audited UCRT `_isatty`, `_setmode`, `_read`, and `_get_osfhandle` declarations."
    )]
    unsafe extern "C" {
        /// Returns non-zero if UCRT `fd` refers to a character/console device.
        ///
        /// # Arguments
        ///
        /// * `fd` - UCRT file descriptor.
        pub(super) fn _isatty(fd: c_int) -> c_int;
        /// Sets the UCRT translation mode (`_O_BINARY` / `_O_TEXT`) on `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - UCRT file descriptor.
        /// * `mode` - Desired translation mode constant.
        pub(super) fn _setmode(fd: c_int, mode: c_int) -> c_int;
        /// Reads up to `cnt` bytes from UCRT `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - UCRT file descriptor.
        /// * `buf` - Destination byte buffer.
        /// * `cnt` - Maximum byte count to read.
        pub(super) fn _read(fd: c_int, buf: *mut c_void, cnt: c_uint) -> c_int;
        /// Maps a UCRT file descriptor to its underlying Win32 OS `HANDLE`.
        ///
        /// # Arguments
        ///
        /// * `fd` - UCRT file descriptor.
        pub(super) fn _get_osfhandle(fd: c_int) -> isize;
    }

    /// Syscall seam for Win32 Console VT mode, pipe peeking, and UCRT `stdin` reads.
    pub trait Win32ScreenIoBackend {
        /// Returns `(stdout_handle_addr, get_console_mode_ok, mode)` for `STD_OUTPUT_HANDLE`.
        fn query_stdout_console(&self) -> (usize, c_int, u32);
        /// Returns `(stdin_handle_addr, get_console_mode_ok, mode)` for `STD_INPUT_HANDLE`.
        fn query_stdin_console(&self) -> (usize, c_int, u32);
        /// Applies `mode` to Win32 console `handle_addr`.
        ///
        /// # Arguments
        ///
        /// * `handle_addr` - Console handle provenance address.
        /// * `mode` - Console mode bitmask.
        fn set_console_mode(&self, handle_addr: usize, mode: u32);
        /// Queries `_get_osfhandle(fd)` (`-1` on invalid descriptor).
        ///
        /// # Arguments
        ///
        /// * `fd` - UCRT file descriptor.
        fn osfhandle(&self, fd: c_int) -> isize;
        /// Returns `true` when `raw_h` is a Win32 pipe (`GetFileType == FILE_TYPE_PIPE`).
        ///
        /// # Arguments
        ///
        /// * `raw_h` - Raw Win32 handle from `_get_osfhandle`.
        fn is_pipe_handle(&self, raw_h: isize) -> bool;
        /// Peeks `(ok, avail_bytes)` on pipe handle `raw_h` (`ok == false` on broken/closed pipe).
        ///
        /// # Arguments
        ///
        /// * `raw_h` - Raw Win32 pipe handle.
        fn peek_pipe(&self, raw_h: isize) -> (bool, u32);
        /// Calls `WaitForSingleObject` on non-pipe handle `raw_h` (`true` on `WAIT_OBJECT_0`).
        ///
        /// # Arguments
        ///
        /// * `raw_h` - Raw Win32 handle.
        /// * `wait_ms` - Timeout in milliseconds (`INFINITE` for unbounded).
        fn wait_handle(&self, raw_h: isize, wait_ms: u32) -> bool;
        /// Reads at most 1 byte from UCRT `fd`, returning `(bytes_read, byte_val)`.
        ///
        /// # Arguments
        ///
        /// * `fd` - UCRT file descriptor.
        fn read_one_byte(&self, fd: c_int) -> (c_int, u8);
    }

    /// Production [`Win32ScreenIoBackend`] backed by `kernel32` and UCRT.
    #[derive(Debug)]
    pub struct Kernel32ScreenIoBackend;

    impl Win32ScreenIoBackend for Kernel32ScreenIoBackend {
        /// Queries `GetStdHandle(STD_OUTPUT_HANDLE)` + `GetConsoleMode`.
        fn query_stdout_console(&self) -> (usize, c_int, u32) {
            #[expect(
                unsafe_code,
                reason = "Audited `GetStdHandle` + `GetConsoleMode` probe."
            )]
            // SAFETY: `mode` is stack-allocated; `GetConsoleMode` returns `0` cleanly on pipes/null.
            unsafe {
                let h = GetStdHandle(STD_OUTPUT_HANDLE);
                let mut mode = 0_u32;
                let ok = GetConsoleMode(h, &raw mut mode);
                (h.expose_provenance(), ok, mode)
            }
        }

        /// Queries `GetStdHandle(STD_INPUT_HANDLE)` + `GetConsoleMode`.
        fn query_stdin_console(&self) -> (usize, c_int, u32) {
            #[expect(
                unsafe_code,
                reason = "Audited `GetStdHandle` + `GetConsoleMode` probe."
            )]
            // SAFETY: `mode` is stack-allocated; `GetConsoleMode` returns `0` cleanly on pipes/null.
            unsafe {
                let h = GetStdHandle(STD_INPUT_HANDLE);
                let mut mode = 0_u32;
                let ok = GetConsoleMode(h, &raw mut mode);
                (h.expose_provenance(), ok, mode)
            }
        }

        /// Calls `SetConsoleMode`.
        ///
        /// # Arguments
        ///
        /// * `handle_addr` - Console handle provenance address.
        /// * `mode` - Console mode bitmask.
        fn set_console_mode(&self, handle_addr: usize, mode: u32) {
            #[expect(unsafe_code, reason = "Audited `SetConsoleMode` call.")]
            // SAFETY: `handle_addr` came from `GetStdHandle`.
            unsafe {
                let _ignored =
                    SetConsoleMode(core::ptr::with_exposed_provenance_mut(handle_addr), mode);
            }
        }

        /// Calls UCRT `_get_osfhandle(fd)` with fastfail suppressed.
        ///
        /// # Arguments
        ///
        /// * `fd` - UCRT file descriptor.
        fn osfhandle(&self, fd: c_int) -> isize {
            #[expect(unsafe_code, reason = "Audited UCRT `_get_osfhandle` call.")]
            crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| {
                // SAFETY: `_get_osfhandle` returns `-1` cleanly when UCRT invalid-parameter fastfail is suppressed.
                unsafe { _get_osfhandle(fd) }
            })
        }

        /// Calls `GetFileType` comparing against `FILE_TYPE_PIPE`.
        ///
        /// # Arguments
        ///
        /// * `raw_h` - Raw Win32 handle.
        fn is_pipe_handle(&self, raw_h: isize) -> bool {
            #[expect(unsafe_code, reason = "Audited `GetFileType` query.")]
            // SAFETY: `GetFileType` accepts any Win32 handle value and returns `FILE_TYPE_*`.
            unsafe {
                GetFileType(core::ptr::with_exposed_provenance_mut(
                    raw_h.cast_unsigned(),
                )) == FILE_TYPE_PIPE
            }
        }

        /// Calls `PeekNamedPipe` on `raw_h`.
        ///
        /// # Arguments
        ///
        /// * `raw_h` - Raw Win32 pipe handle.
        fn peek_pipe(&self, raw_h: isize) -> (bool, u32) {
            let mut avail = 0_u32;
            #[expect(unsafe_code, reason = "Audited `PeekNamedPipe` query.")]
            // SAFETY: `avail` is stack-allocated and all optional pointers are null.
            let ok = unsafe {
                PeekNamedPipe(
                    core::ptr::with_exposed_provenance_mut(raw_h.cast_unsigned()),
                    core::ptr::null_mut(),
                    0,
                    core::ptr::null_mut(),
                    &raw mut avail,
                    core::ptr::null_mut(),
                )
            };
            (ok != 0, avail)
        }

        /// Calls `WaitForSingleObject` on `raw_h`.
        ///
        /// # Arguments
        ///
        /// * `raw_h` - Raw Win32 handle.
        /// * `wait_ms` - Timeout in milliseconds.
        fn wait_handle(&self, raw_h: isize, wait_ms: u32) -> bool {
            #[expect(unsafe_code, reason = "Audited `WaitForSingleObject` call.")]
            // SAFETY: `raw_h` is a valid non-`-1` handle.
            unsafe {
                WaitForSingleObject(
                    core::ptr::with_exposed_provenance_mut(raw_h.cast_unsigned()),
                    wait_ms,
                ) == WAIT_OBJECT_0
            }
        }

        /// Calls UCRT `_setmode(fd, _O_BINARY)` + `_read(fd, &mut byte, 1)` with fastfail suppressed.
        ///
        /// # Arguments
        ///
        /// * `fd` - UCRT file descriptor.
        fn read_one_byte(&self, fd: c_int) -> (c_int, u8) {
            let mut byte = 0_u8;
            #[expect(unsafe_code, reason = "Audited UCRT `_setmode` + 1-byte `_read` call.")]
            let n = crate::cob_gcobol_posix_abi::with_suppressed_ucrt_invalid_param(|| {
                // SAFETY: `byte` is a 1-byte stack slot and UCRT invalid-parameter fastfail is suppressed.
                unsafe {
                    let _ignored = _setmode(fd, O_BINARY);
                    _read(fd, (&raw mut byte).cast(), 1)
                }
            });
            (n, byte)
        }
    }

    /// Enables Win32 `ENABLE_VIRTUAL_TERMINAL_PROCESSING` on `STD_OUTPUT_HANDLE` when attached to a console.
    ///
    /// # Arguments
    ///
    /// * `backend` - Win32 console/pipe I/O backend.
    pub fn ensure_vt_output_with(backend: &dyn Win32ScreenIoBackend) {
        let (h_out, ok, mode) = backend.query_stdout_console();
        if ok != 0 {
            backend.set_console_mode(h_out, mode | ENABLE_VT_OUTPUT);
        }
    }

    /// Polls `stdin_fd` for up to `timeout_ms` (`-1` = infinite) and reads 1 byte via `backend`.
    ///
    /// # Arguments
    ///
    /// * `stdin_fd` - UCRT input file descriptor.
    /// * `timeout_ms` - Timeout in milliseconds (`-1` = infinite).
    /// * `backend` - Win32 console/pipe I/O backend.
    pub fn poll_stdin_byte_with(
        stdin_fd: c_int,
        timeout_ms: i32,
        backend: &dyn Win32ScreenIoBackend,
    ) -> Option<coblang_common::Result<u8>> {
        let (h_in, in_ok, orig_con_mode) = backend.query_stdin_console();
        if in_ok != 0 {
            backend.set_console_mode(h_in, ENABLE_VT_INPUT);
        }
        let restore_con = || {
            if in_ok != 0 {
                backend.set_console_mode(h_in, orig_con_mode);
            }
        };
        let raw_h = backend.osfhandle(stdin_fd);
        if raw_h != -1 {
            let ready = if backend.is_pipe_handle(raw_h) {
                let start_ms = crate::rt_pal::rt_monotonic_ms();
                let limit_ms = u64::try_from(timeout_ms).unwrap_or(0);
                loop {
                    let (ok, avail) = backend.peek_pipe(raw_h);
                    if !ok || avail > 0 {
                        break true;
                    }
                    if timeout_ms >= 0
                        && crate::rt_pal::rt_monotonic_ms().saturating_sub(start_ms) >= limit_ms
                    {
                        break false;
                    }
                    crate::rt_pal::rt_sleep_ms(1);
                }
            } else {
                let wait_ms = if timeout_ms < 0 {
                    INFINITE
                } else {
                    u32::try_from(timeout_ms).unwrap_or(0)
                };
                backend.wait_handle(raw_h, wait_ms)
            };
            if !ready {
                restore_con();
                return None;
            }
        }
        let (n, byte) = backend.read_one_byte(stdin_fd);
        restore_con();
        if n <= 0 {
            return Some(Err(coblang_common::CoblangError::ScreenBackend {
                message: String::from("_read(stdin) EOF"),
            }));
        }
        Some(Ok(byte))
    }
}

#[cfg(windows)]
#[doc(hidden)]
/// Hidden Windows screen-I/O test seam re-exporting console/pipe backend traits and helpers.
pub mod win32_test_support {
    pub use super::poll_stdin_byte;
    pub use super::win32_console::{
        Kernel32ScreenIoBackend, Win32ScreenIoBackend, ensure_vt_output_with, poll_stdin_byte_with,
    };
}

/// Submodule `line_editor_abi` of `screen_abi`.
mod line_editor_abi;

/// Submodule `staging_and_coords` of `screen_abi`.
mod staging_and_coords;

/// Submodule `tty_console_io` of `screen_abi`.
mod tty_console_io;

use coblang_screen::{
    CellStyle, ColSpec, CursorPosition, CursorVisibility, KeyEvent, LineSpec, ScreenAttrFlags,
    ScreenDimensions, VirtualGridBackend,
};

use std::collections::{BTreeMap, VecDeque};

use std::sync::{Mutex, OnceLock};

pub use self::line_editor_abi::{CBL_GC_SET_SCR_SIZE, CBL_GC_WINDOW, CBL_GET_CSR_POS};

pub use self::staging_and_coords::{
    coblang_rt_screen_execute_accept, coblang_rt_screen_execute_display,
    coblang_rt_screen_stage_display_item, coblang_rt_screen_stage_edit_item,
};

pub use self::tty_console_io::{
    coblang_rt_screen_begin_stmt, coblang_rt_screen_set_attr, current_screen_snapshot_utf8,
    fd_is_tty, notify_headless_pty_accept_ready, poll_stdin_byte, push_test_screen_keys,
    push_test_stdin_bytes, reset_screen_runtime_state, set_test_stdio_fds, should_write_live_tty,
};

#[cfg(any(unix, target_os = "wasi"))]
#[expect(
    unsafe_code,
    reason = "Audited POSIX/WASI `isatty`, `poll`, and `read` FFI declarations for raw TTY key polling."
)]
unsafe extern "C" {
    /// Returns non-zero if `fd` refers to an open terminal device.
    ///
    /// # Arguments
    ///
    /// * `fd` - File descriptor to query.
    #[cfg(unix)]
    fn isatty(fd: core::ffi::c_int) -> core::ffi::c_int;
    /// Waits for events on a set of file descriptors.
    ///
    /// # Arguments
    ///
    /// * `fds` - Pointer to `PollFd` array.
    /// * `nfds` - Number of `PollFd` entries.
    /// * `timeout` - Timeout in milliseconds (`-1` blocks indefinitely).
    fn poll(
        fds: *mut PollFd,
        nfds: core::ffi::c_uint,
        timeout: core::ffi::c_int,
    ) -> core::ffi::c_int;
    /// Reads up to `count` bytes from `fd` into `buf`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open file descriptor.
    /// * `buf` - Destination buffer pointer.
    /// * `count` - Maximum byte count to read.
    fn read(fd: core::ffi::c_int, buf: *mut core::ffi::c_void, count: usize) -> isize;
}

/// POSIX `struct pollfd` layout (`fd`, `events`, `revents`).
#[cfg(any(unix, target_os = "wasi"))]
#[repr(C)]
struct PollFd {
    /// File descriptor (`0` for `STDIN_FILENO`).
    fd: core::ffi::c_int,
    /// Requested event mask (`POLLIN = 0x0001`).
    events: core::ffi::c_short,
    /// Returned event mask.
    revents: core::ffi::c_short,
}

/// POSIX `POLLIN` bit (`0x0001`).
#[cfg(any(unix, target_os = "wasi"))]
const POLLIN_MASK: core::ffi::c_short = 0x0001;

/// Dynamic coordinate mode encoded across the C-ABI boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RtCoord {
    /// Omitted coordinate.
    Omitted,
    /// `LINE 0` / `COLUMN 0`.
    Zero,
    /// 1-based absolute row or column.
    Absolute(u16),
    /// `+ n` relative offset.
    Plus(u16),
    /// `- n` relative offset.
    Minus(u16),
}

/// Live data binding for a runtime screen item assembled before `DISPLAY` or `ACCEPT`.
#[derive(Debug, Clone)]
enum RtItemBinding {
    /// Pure directive (`BLANK SCREEN`, `BELL`, etc.) without text cells.
    ActionOnly,
    /// Read-only display bytes (`VALUE`, `FROM`, or `DISPLAY expr`).
    DisplayOnly {
        /// Formatted display bytes.
        bytes: Vec<u8>,
        /// Whether `VALUE ALL` tiling applies.
        repeat_all: bool,
        /// Whether raw `LOW-VALUES` no-advance cursor positioning applies (`0008`/`0009`).
        low_values_noop: bool,
    },
    /// Editable field (`TO` or `USING` or `FROM ... TO`).
    Editable {
        /// Initial display bytes (from `USING`, `FROM`, or spaces).
        init_bytes: Vec<u8>,
        /// Whether edit buffer pre-loads `init_bytes` (`USING` without `NO UPDATE`, or `UPDATE`).
        preload_edit: bool,
        /// Destination COBOL storage address.
        dst_addr: usize,
        /// Destination COBOL byte length.
        dst_len: usize,
        /// Serialized `RuntimeFieldSpec` bytes for committing edited text into `dst_addr`.
        dst_spec: Vec<u8>,
    },
}

/// Flattened runtime screen item staged for `DISPLAY` or `ACCEPT`.
#[derive(Debug, Clone)]
struct StagedScreenItem {
    /// Optional owning `screen_id` (honors `SET screen_id ATTRIBUTE ...`).
    screen_id: Option<u32>,
    /// Optional compact `AT` `(val, digits)` override.
    at_compact: Option<(u32, u8)>,
    /// Vertical coordinate spec.
    line: LineSpec,
    /// Horizontal coordinate spec.
    col: ColSpec,
    /// Whether raw `LINE` exceeded active screen rows prior to clamping.
    raw_line_overflow: bool,
    /// Whether raw `COLUMN` exceeded active screen columns prior to clamping.
    raw_col_overflow: bool,
    /// Attribute bitmask (`ScreenAttrFlags`).
    attr_bits: u32,
    /// Foreground color (`< 0` = default, `0..=15` = CGA/ANSI color).
    fg_color: i32,
    /// Background color (`< 0` = default, `0..=15` = CGA/ANSI color).
    bg_color: i32,
    /// Visible cell width (`0` for `ActionOnly`).
    width: u16,
    /// Optional `PROMPT` fill byte (`None` when disabled).
    prompt_byte: Option<u8>,
    /// Scroll signed line count (`> 0` up, `< 0` down).
    scroll_lines: i32,
    /// Data binding.
    binding: RtItemBinding,
}

/// Active `CBL_GC_WINDOW` window descriptor for `0069_system_function_cbl_gc_window`.
#[derive(Debug, Clone)]
struct ManagedGcWindow {
    /// 1-based assigned window number (`1..=20`).
    number: i16,
    /// 1-based top row.
    start_line: i16,
    /// 1-based left column.
    start_col: i16,
    /// Height in rows.
    lines: i16,
    /// Width in columns.
    cols: i16,
    /// Foreground color.
    fg_color: i16,
    /// Background color.
    bg_color: i16,
    /// Visibility flags (`0` = visible, `1` = hidden).
    flags: i16,
}

/// Thread-local TUI runtime state across `DISPLAY`, `ACCEPT`, `SET ATTRIBUTE`, and `CBL_GC_WINDOW`.
struct ScreenRuntimeState {
    /// Active terminal dimensions (`24x80` default).
    dims: ScreenDimensions,
    /// Persistent virtual cursor position across consecutive `DISPLAY` / `ACCEPT` calls.
    cursor: CursorPosition,
    /// Per-`screen_id` `(on_bits, off_bits)` mutations from `SET ... ATTRIBUTE`.
    attr_overrides: BTreeMap<u32, (u32, u32)>,
    /// Staged items for the in-progress `DISPLAY` or `ACCEPT` statement.
    staged: Vec<StagedScreenItem>,
    /// File descriptor polled for live keyboard input (`0` = `STDIN_FILENO` by default).
    stdin_fd: core::ffi::c_int,
    /// File descriptor checked for live TTY output (`1` = `STDOUT_FILENO` by default).
    stdout_fd: core::ffi::c_int,
    /// Buffered lookahead bytes on `STDIN_FILENO`.
    stdin_lookahead: VecDeque<u8>,
    /// Deterministic injected `KeyEvent` queue for headless unit tests.
    injected_keys: VecDeque<KeyEvent>,
    /// Captured output buffer for headless unit tests when `capture_headless` is enabled.
    captured_ansi: Vec<u8>,
    /// Deterministic virtual screen framebuffer (`24x80` default) inspectable on WebAssembly and headless hosts.
    virtual_grid: VirtualGridBackend,
    /// Managed `CBL_GC_WINDOW` z-ordered stack (index `0` = bottom, `last` = top).
    windows: Vec<ManagedGcWindow>,
    /// Next monotonic window number (`1..`).
    next_win_num: i16,
}

/// Process-wide screen engine state.
static SCREEN_STATE: OnceLock<Mutex<ScreenRuntimeState>> = OnceLock::new();

/// Live ANSI VT100 terminal backend writing directly to stdout (plus test capture buffer and virtual grid).
#[derive(Debug)]
pub struct LiveAnsiBackend<'a> {
    /// Screen dimensions.
    pub dims: ScreenDimensions,
    /// Current cursor position.
    pub cursor: CursorPosition,
    /// Current cursor visibility.
    pub visibility: CursorVisibility,
    /// Reference to test capture buffer.
    pub capture: &'a mut Vec<u8>,
    /// Mirrored deterministic virtual character grid.
    pub grid: &'a mut VirtualGridBackend,
    /// Whether stdout is connected to a real TTY (suppresses stdout noise when non-TTY in unit tests).
    pub write_stdout: bool,
}

/// Inter-byte poll timeout (`250ms`) used once `0x1B` (`ESC`) has been received on `stdin_fd` so
/// split multi-byte VT100 CSI / SS3 sequences never time out under multi-core JIT or emulation load.
const ESCAPE_SEQ_POLL_MS: i32 = 250;

/// Geometry and attribute parameters passed to `push_staged_item`.
#[derive(Clone, Copy)]
struct StagedItemParams {
    /// Owning `screen_id` (`< 0` for ad-hoc items).
    screen_id: i32,
    /// Compact `AT` coordinate integer (`< 0` when omitted).
    at_val: i64,
    /// `AT` digit count (`4` or `6`).
    at_digits: u32,
    /// `LINE` coordinate kind (`0..=3`).
    line_kind: u32,
    /// `LINE` coordinate value.
    line_val: i64,
    /// `COL` coordinate kind (`0..=3`).
    col_kind: u32,
    /// `COL` coordinate value.
    col_val: i64,
    /// `ScreenAttrFlags` bitmask.
    attr_bits: u32,
    /// Foreground color code.
    fg_color: i32,
    /// Background color code.
    bg_color: i32,
    /// Prompt ASCII byte (`< 0` when disabled).
    prompt_byte: i32,
    /// Signed scroll line count.
    scroll_lines: i32,
    /// Display/edit cell width.
    width: u16,
}

/// Mutable in-flight editable field during `coblang_rt_screen_execute_accept`.
struct LiveFieldEditor {
    /// 1-based starting cell coordinate.
    pos: CursorPosition,
    /// Visual style.
    style: CellStyle,
    /// Attribute flags.
    flags: ScreenAttrFlags,
    /// Optional prompt character byte.
    prompt_byte: Option<u8>,
    /// Visible width (`>= 1`).
    width: u16,
    /// Editable character cells (`len == width`).
    chars: Vec<char>,
    /// Destination COBOL memory address.
    dst_addr: usize,
    /// Destination byte length.
    dst_len: usize,
    /// Serialized `RuntimeFieldSpec` bytes.
    dst_spec: Vec<u8>,
}

/// Strongly-typed horizontal cursor navigation command.
#[derive(Debug, Clone, Copy)]
enum HorizNav {
    /// Jump to first non-space or start of field.
    Home,
    /// Jump to end of text or last cell of field.
    End,
    /// Move 1 cell left (or wrap to previous field).
    Left,
    /// Move 1 cell right (or wrap to next field).
    Right,
    /// Word-left jump.
    AltLeft,
    /// Word-right jump.
    AltRight,
}

/// Strongly-typed deletion command inside an editable field.
#[derive(Debug, Clone, Copy)]
enum DeleteNav {
    /// Delete cell before cursor and shift left.
    Backspace,
    /// Delete cell at cursor and shift left.
    Delete,
    /// Blank from cursor to end of field.
    AltDelete,
}

/// Tag bit marking an ACUCOBOL / `GnuCOBOL` combined `COLOR` bitmask packed in `fg_color`/`bg_color`.
const COMBINED_COLOR_TAG: i32 = 0x4000_0000;
