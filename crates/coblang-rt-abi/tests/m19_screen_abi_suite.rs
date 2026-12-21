//! Comprehensive C-ABI integration and branch-coverage tests for `coblang_rt::screen_abi` (`M19`).

use std::ffi::c_int;
use std::ptr;
use std::sync::{Mutex, MutexGuard};

use coblang_common::{DigitCount, Result, ScaleFactor};
use coblang_decimal::{OverpunchDialect, PackedSignPolicy};
use coblang_hir::{BlankZeroSpec, HirDisplayStyle, HirType, JustifiedSpec, NumericSignSpec};
use coblang_pic::MoveFieldDesc;
use coblang_rt::screen_abi::{
    CBL_GC_SET_SCR_SIZE, CBL_GC_WINDOW, CBL_GET_CSR_POS, LiveAnsiBackend,
    coblang_rt_screen_begin_stmt, coblang_rt_screen_execute_accept,
    coblang_rt_screen_execute_display, coblang_rt_screen_set_attr,
    coblang_rt_screen_stage_display_item, coblang_rt_screen_stage_edit_item, fd_is_tty,
    push_test_screen_keys, push_test_stdin_bytes, reset_screen_runtime_state, set_test_stdio_fds,
};
use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
use coblang_screen::{
    CellStyle, CursorPosition, CursorVisibility, KeyEvent, ScreenAttrFlags, ScreenColor,
    ScreenDimensions, ScreenRow, TerminalBackend,
};

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "POSIX `pipe`/`write`/`close`/`posix_openpt` declarations for pipe & PTY fd tests."
)]
unsafe extern "C" {
    /// Creates an anonymous POSIX pipe `[read_fd, write_fd]`.
    ///
    /// # Arguments
    ///
    /// * `fds` - Test `*mut c_int` fds argument.
    fn pipe(fds: *mut c_int) -> c_int;
    /// Writes `count` bytes from `buf` to `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Test `c_int` fd argument.
    /// * `buf` - Test `*const core::ffi::c_void` buf argument.
    /// * `count` - Test `usize` count argument.
    fn write(fd: c_int, buf: *const core::ffi::c_void, count: usize) -> isize;
    /// Closes file descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Test `c_int` fd argument.
    fn close(fd: c_int) -> c_int;
    /// Opens a pseudo-terminal master device (`O_RDWR | O_NOCTTY`).
    ///
    /// # Arguments
    ///
    /// * `flags` - Test `c_int` flags argument.
    fn posix_openpt(flags: c_int) -> c_int;
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Audited UCRT `_open_osfhandle`, `_write`, and `_close` declarations for M19 pipe/TTY fd tests."
)]
unsafe extern "C" {
    /// Associates a UCRT descriptor with a Win32 OS `HANDLE`.
    ///
    /// # Arguments
    ///
    /// * `osfhandle` - Raw Win32 handle.
    /// * `flags` - UCRT open flags (`0`).
    fn _open_osfhandle(osfhandle: isize, flags: c_int) -> c_int;
    /// Writes `cnt` bytes from `buf` to UCRT `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Open UCRT descriptor.
    /// * `buf` - Source byte buffer.
    /// * `cnt` - Byte count.
    fn _write(fd: c_int, buf: *const core::ffi::c_void, cnt: core::ffi::c_uint) -> c_int;
    /// Closes UCRT descriptor `fd`.
    ///
    /// # Arguments
    ///
    /// * `fd` - Descriptor to close.
    fn _close(fd: c_int) -> c_int;
}

/// Opens a character-device / PTY descriptor (`posix_openpt` on Unix, `"NUL"` `FILE_TYPE_CHAR` on Windows).
fn open_test_tty_fd() -> c_int {
    #[cfg(unix)]
    #[expect(unsafe_code, reason = "Audited `posix_openpt` call.")]
    // SAFETY: `posix_openpt` opens an unattached PTY master descriptor.
    unsafe {
        posix_openpt(0x0002 | 0x20000)
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::IntoRawHandle as _;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("NUL")
            .map_or(-1, |f| {
                #[expect(
                    unsafe_code,
                    reason = "Transfers `NUL` `HANDLE` to UCRT `_open_osfhandle`."
                )]
                // SAFETY: `f.into_raw_handle()` transfers exclusive ownership to UCRT `_open_osfhandle`.
                unsafe {
                    _open_osfhandle(f.into_raw_handle() as isize, 0)
                }
            })
    }
}

/// Creates a C-runtime `(read_fd, write_fd)` pipe pair across Unix and Windows UCRT.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn open_test_pipe_fds() -> (c_int, c_int) {
    #[cfg(unix)]
    #[expect(unsafe_code, reason = "Audited POSIX `pipe` call.")]
    // SAFETY: `fds` is a 2-element stack array.
    unsafe {
        let mut fds = [0_i32; 2];
        assert_eq!(pipe(fds.as_mut_ptr()), 0);
        fds.into()
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::IntoRawHandle as _;
        let (reader, writer) = std::io::pipe().unwrap_or_else(|_| std::process::abort());
        #[expect(
            unsafe_code,
            reason = "Transfers pipe `HANDLE`s to UCRT `_open_osfhandle`."
        )]
        // SAFETY: `into_raw_handle` transfers ownership of both pipe endpoints to UCRT descriptors.
        unsafe {
            (
                _open_osfhandle(reader.into_raw_handle() as isize, 0),
                _open_osfhandle(writer.into_raw_handle() as isize, 0),
            )
        }
    }
}

/// Writes `bytes` to C-runtime `fd`.
///
/// # Arguments
///
/// * `fd` - Open C-runtime write descriptor.
/// * `bytes` - Byte slice to write.
fn write_test_fd(fd: c_int, bytes: &[u8]) {
    #[cfg(unix)]
    #[expect(unsafe_code, reason = "Audited POSIX `write` call.")]
    // SAFETY: `bytes` is a valid slice.
    unsafe {
        let _ignored = write(fd, bytes.as_ptr().cast(), bytes.len());
    }
    #[cfg(windows)]
    #[expect(unsafe_code, reason = "Audited UCRT `_write` call.")]
    // SAFETY: `bytes` is a valid slice.
    unsafe {
        let _ignored = _write(
            fd,
            bytes.as_ptr().cast(),
            core::ffi::c_uint::try_from(bytes.len()).unwrap_or(0),
        );
    }
}

/// Closes C-runtime `fd` when `fd >= 0`.
///
/// # Arguments
///
/// * `fd` - C-runtime descriptor to close.
fn close_test_fd(fd: c_int) {
    if fd >= 0 {
        #[cfg(unix)]
        #[expect(unsafe_code, reason = "Audited POSIX `close` call.")]
        // SAFETY: Validated `fd >= 0`.
        unsafe {
            let _ignored = close(fd);
        }
        #[cfg(windows)]
        #[expect(unsafe_code, reason = "Audited UCRT `_close` call.")]
        // SAFETY: Validated `fd >= 0`.
        unsafe {
            let _ignored = _close(fd);
        }
    }
}

/// Serializes tests that mutate process-global `SCREEN_STATE`.
static M19_LOCK: Mutex<()> = Mutex::new(());

/// Acquires [`M19_LOCK`], recovering cleanly if poisoned.
fn lock_m19() -> MutexGuard<'static, ()> {
    M19_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Builds an alphanumeric `PIC X(n)` [`RuntimeFieldSpec`].
///
/// # Arguments
///
/// * `len` - Byte length `n`.
fn alpha_spec(len: u32) -> Vec<u8> {
    encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc {
            ty: HirType::Alphanumeric {
                byte_len: len,
                justified: JustifiedSpec::Left,
            },
            overpunch: OverpunchDialect::AsciiGnu,
            decimal_char: b'.',
            currency_symbol: '$',
            display_style: HirDisplayStyle::GnuPrettyWidth,
        },
        packed_sign_rule: PackedSignPolicy::Gnu,
    })
}

/// Builds a signed zoned decimal `PIC S9(3)V9` [`RuntimeFieldSpec`].
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
fn signed_num_spec() -> Result<Vec<u8>> {
    Ok(encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc {
            ty: HirType::ZonedDecimal {
                digits: DigitCount::try_new(4)?,
                scale: ScaleFactor::try_new(1)?,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            overpunch: OverpunchDialect::AsciiGnu,
            decimal_char: b'.',
            currency_symbol: '$',
            display_style: HirDisplayStyle::GnuPrettyWidth,
        },
        packed_sign_rule: PackedSignPolicy::Gnu,
    }))
}

/// Feeds `seq` into `stdin_lookahead` and executes a single 0-editor `ACCEPT`.
///
/// # Arguments
///
/// * `seq` - Raw byte sequence to decode.
#[expect(unsafe_code, reason = "Invokes `coblang_rt_screen_execute_accept`.")]
fn run_omitted_with_bytes(seq: &[u8]) -> i32 {
    push_test_stdin_bytes(seq.iter().copied());
    coblang_rt_screen_begin_stmt();
    // SAFETY: Null optional pointers.
    unsafe {
        coblang_rt_screen_execute_accept(
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
        )
    }
}

/// Exercises all [`TerminalBackend`] methods on [`LiveAnsiBackend`] and [`fd_is_tty`].
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m19_live_ansi_backend_and_fd_is_tty() -> Result<()> {
    let mut cap = Vec::new();
    let mut grid = coblang_screen::VirtualGridBackend::new_24x80();
    let mut b = LiveAnsiBackend {
        dims: ScreenDimensions::STANDARD_24X80,
        cursor: CursorPosition::HOME,
        visibility: CursorVisibility::Normal,
        capture: &mut cap,
        grid: &mut grid,
        write_stdout: false,
    };
    assert_eq!(b.dimensions(), ScreenDimensions::STANDARD_24X80);
    assert_eq!(b.cursor(), CursorPosition::HOME);
    assert_eq!(b.cursor_visibility(), CursorVisibility::Normal);
    b.set_cursor(CursorPosition::HOME)?;
    b.set_cursor_visibility(CursorVisibility::Hidden)?;
    b.set_cursor_visibility(CursorVisibility::Normal)?;
    b.set_cursor_visibility(CursorVisibility::High)?;
    let full_style = CellStyle {
        fg: Some(ScreenColor::Red),
        bg: Some(ScreenColor::Blue),
        attrs: ScreenAttrFlags::VISUAL_STYLE_MASK,
    };
    let low_style = CellStyle {
        fg: None,
        bg: None,
        attrs: ScreenAttrFlags::LOWLIGHT,
    };
    b.clear_screen(full_style)?;
    b.clear_line(ScreenRow::ONE, low_style)?;
    b.erase_to_end_of_line(CursorPosition::HOME, low_style)?;
    b.erase_to_end_of_screen(CursorPosition::HOME, full_style)?;
    b.ring_bell()?;
    let _ignored = b.write_span(CursorPosition::HOME, "A\x01B", full_style)?;
    b.flush()?;
    assert_eq!(b.read_key()?, KeyEvent::Eof);

    b.write_stdout = true;
    b.ring_bell()?;
    b.flush()?;

    assert!(!fd_is_tty(-1));
    let pty_fd = open_test_tty_fd();
    if pty_fd >= 0 {
        let _ignored = fd_is_tty(pty_fd);
        close_test_fd(pty_fd);
    }
    Ok(())
}

/// Exercises `DISPLAY` staging, `SET ATTRIBUTE`, coordinates, `AT` 4/6-digit, `EC-SCREEN-*` overflows,
/// scroll up/down, `BLANK`/`ERASE`/`BELL`, `LOW-VALUES`, `BLANK WHEN ZERO`, and `SECURE`.
#[test]
#[expect(
    unsafe_code,
    reason = "Invokes M19 C-ABI display staging and execution entrypoints."
)]
fn m19_display_geometry_styles_and_exceptions() {
    let _g = lock_m19();
    reset_screen_runtime_state();
    let mut crt4 = [0_u8; 4];

    coblang_rt_screen_begin_stmt();
    coblang_rt_screen_set_attr(
        5,
        ScreenAttrFlags::BLINK.bits(),
        ScreenAttrFlags::BELL.bits(),
    );
    coblang_rt_screen_set_attr(
        5,
        ScreenAttrFlags::BELL.bits(),
        ScreenAttrFlags::BLINK.bits(),
    );

    let all_directives = ScreenAttrFlags::GROUP_ENTRY_DIRECTIVES.bits();
    let bwz = ScreenAttrFlags::BLANK_WHEN_ZERO.bits();
    // SAFETY: Valid static/stack pointers.
    unsafe {
        coblang_rt_screen_stage_display_item(
            5,
            -1,
            0,
            1,
            0,
            1,
            0,
            all_directives,
            9,
            2,
            2,
            0,
            0,
            ptr::null(),
            0,
        );
        coblang_rt_screen_stage_display_item(
            -1,
            -1,
            0,
            1,
            0,
            0,
            0,
            0,
            -1,
            -1,
            -1,
            5,
            1,
            b"*-".as_ptr(),
            2,
        );
        coblang_rt_screen_stage_display_item(
            -1,
            -1,
            0,
            0,
            0,
            1,
            0,
            0,
            -1,
            -1,
            0,
            0,
            0,
            [0_u8; 2].as_ptr(),
            2,
        );
        coblang_rt_screen_stage_display_item(
            -1,
            -1,
            0,
            2,
            1,
            2,
            2,
            bwz,
            1,
            0,
            0,
            2,
            0,
            b"00".as_ptr(),
            2,
        );
        let _ignored = coblang_rt_screen_execute_display(
            ptr::null_mut(),
            0,
            crt4.as_mut_ptr(),
            4,
            ptr::null_mut(),
        );
    }
}

/// Exercises `stage_edit_item` during `DISPLAY`, compact `AT` 4/6-digit coordinates, and out-of-bounds exception status.
#[test]
#[expect(
    unsafe_code,
    reason = "Invokes M19 C-ABI display staging and execution entrypoints."
)]
fn m19_display_edit_items_compact_at_and_exceptions() {
    let _g = lock_m19();
    reset_screen_runtime_state();
    let spec4 = alpha_spec(4);
    let mut dst4 = *b"ABCD";
    let mut crt4 = [0_u8; 4];

    coblang_rt_screen_begin_stmt();
    // SAFETY: Valid static/stack pointers.
    unsafe {
        coblang_rt_screen_stage_display_item(
            -1,
            -1,
            0,
            0,
            0,
            2,
            2,
            ScreenAttrFlags::BLANK_WHEN_ZERO.bits(),
            -1,
            -1,
            0,
            3,
            0,
            b"1\x012".as_ptr(),
            3,
        );
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            3,
            1,
            3,
            1,
            0,
            0,
            -1,
            -1,
            -1,
            4,
            1,
            dst4.as_ptr(),
            4,
            dst4.as_mut_ptr(),
            4,
            spec4.as_ptr(),
            spec4.len(),
        );
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            3,
            1,
            4,
            ScreenAttrFlags::SECURE.bits(),
            1,
            -1,
            -1,
            -1,
            4,
            0,
            ptr::null(),
            0,
            dst4.as_mut_ptr(),
            4,
            ptr::null(),
            0,
        );
        let _ignored = coblang_rt_screen_execute_display(
            ptr::null_mut(),
            0,
            crt4.as_mut_ptr(),
            4,
            ptr::null_mut(),
        );
    }
}

/// Exercises compact `AT` 4/6-digit coordinates and out-of-bounds `EC-SCREEN-*` status on `DISPLAY`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Invokes M19 C-ABI compact `AT` and exception display entrypoints."
)]
fn m19_display_compact_at_and_exceptions() {
    let _g = lock_m19();
    reset_screen_runtime_state();
    let mut crt3 = [0_u8; 3];
    let mut crt4 = [0_u8; 4];
    let mut cob_crt = [0_u8; 4];

    coblang_rt_screen_begin_stmt();
    // SAFETY: Valid static/stack pointers.
    unsafe {
        for &(at_v, at_d) in &[
            (205_i64, 4_u32),
            (0, 4),
            (9999, 4),
            (10_000, 4),
            (3_006, 6),
            (0, 6),
            (99_099, 6),
            (1_000_000, 6),
        ] {
            coblang_rt_screen_stage_display_item(
                -1,
                at_v,
                at_d,
                0,
                0,
                0,
                0,
                0,
                -1,
                -1,
                0,
                1,
                0,
                b"X".as_ptr(),
                1,
            );
        }
        coblang_rt_screen_stage_display_item(
            -1,
            -1,
            0,
            1,
            99,
            1,
            999,
            0,
            -1,
            -1,
            0,
            0,
            2,
            b"A".as_ptr(),
            1,
        );
        assert_eq!(
            coblang_rt_screen_execute_display(
                ptr::null_mut(),
                0,
                crt3.as_mut_ptr(),
                3,
                cob_crt.as_mut_ptr(),
            ),
            1
        );
        coblang_rt_screen_begin_stmt();
        coblang_rt_screen_stage_display_item(
            99,
            -1,
            0,
            0,
            0,
            0,
            0,
            0,
            -1,
            -1,
            0,
            2,
            0,
            b"OK".as_ptr(),
            2,
        );
        assert_eq!(
            coblang_rt_screen_execute_display(
                ptr::null_mut(),
                0,
                crt4.as_mut_ptr(),
                4,
                ptr::null_mut(),
            ),
            0
        );
    }
}

/// Exercises `poll_stdin_byte`, `read_live_key_event`, `decode_live_escape`, and `decode_live_csi`
/// over POSIX pipes and raw lookahead byte sequences.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Creates POSIX pipes and invokes M19 `ACCEPT` C-ABI entrypoint."
)]
fn m19_live_stdin_pipe_and_vt100_escape_decoder() {
    let _g = lock_m19();
    reset_screen_runtime_state();
    let (rfd, wfd) = open_test_pipe_fds();
    set_test_stdio_fds(rfd, -1);

    let run_omitted = |timeout_ms: i64| -> i32 {
        coblang_rt_screen_begin_stmt();
        // SAFETY: Null optional register pointers.
        unsafe {
            coblang_rt_screen_execute_accept(
                timeout_ms,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            )
        }
    };

    assert_eq!(run_omitted(1), 1);
    for seq in [&b"\x1b"[..], b"\x1bO", b"\x1b[", b"\x1b[[", b"\x1b[1"] {
        push_test_stdin_bytes(seq.iter().copied());
        assert_eq!(run_omitted(0), 1);
    }
    write_test_fd(wfd, b"\x0d");
    assert_eq!(run_omitted(50), 0);
    close_test_fd(wfd);
    assert_eq!(run_omitted(50), 1);
    close_test_fd(rfd);
    set_test_stdio_fds(-1, -1);

    let spec = alpha_spec(4);
    let mut dst = *b"    ";
    coblang_rt_screen_begin_stmt();
    // SAFETY: Stack pointers.
    unsafe {
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            1,
            1,
            1,
            0,
            0,
            -1,
            -1,
            -1,
            4,
            0,
            ptr::null(),
            0,
            dst.as_mut_ptr(),
            4,
            spec.as_ptr(),
            spec.len(),
        );
    }
    push_test_stdin_bytes(b"\x01A\x08\x7f\x0d\x0a".iter().copied());
    // SAFETY: Null optional pointers.
    unsafe {
        assert_eq!(
            coblang_rt_screen_execute_accept(
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            ),
            0
        );
    }

    let _ignored = run_omitted_with_bytes(b"\x0dA");
    let _ignored = run_omitted_with_bytes(b"");
}

/// Exercises VT100 `SS3`, `Alt+key`, and `CSI` escape sequence decoding in `screen_abi`.
#[test]
fn m19_vt100_escape_and_csi_sequences() {
    let _g = lock_m19();
    reset_screen_runtime_state();
    set_test_stdio_fds(-1, -1);

    for seq in [
        &b"A"[..],
        b"\x01",
        b"\x08",
        b"\x7f",
        b"\x0a",
        b"\x09",
        b"\x04",
        b"\x1bOP",
        b"\x1bOH",
        b"\x1bOF",
        b"\x1bOA",
        b"\x1bOB",
        b"\x1bOC",
        b"\x1bOD",
        b"\x1bOx",
        b"\x1bb",
        b"\x1bf",
        b"\x1bd",
        b"\x1b?",
        b"\x1b[A",
        b"\x1b[B",
        b"\x1b[C",
        b"\x1b[D",
        b"\x1b[H",
        b"\x1b[F",
        b"\x1b[Z",
        b"\x1b[[A",
        b"\x1b[[Z",
        b"\x1b[12;3C",
        b"\x1b[1;5C",
        b"\x1b[1;12~",
        b"\x1b[1;3D",
        b"\x1b[1;5D",
        b"\x1b[1~",
        b"\x1b[2~",
        b"\x1b[3;3~",
        b"\x1b[3~",
        b"\x1b[4~",
        b"\x1b[5~",
        b"\x1b[6~",
        b"\x1b[10~",
        b"\x1b[11~",
        b"\x1b[16~",
        b"\x1b[17~",
        b"\x1b[22~",
        b"\x1b[23~",
        b"\x1b[25~",
        b"\x1b[99~",
        b"\x1b[1X",
        b"\x1b[?",
    ] {
        let _ignored = run_omitted_with_bytes(seq);
    }
}

/// Stages background display items for `m19_multi_field_editor_constraints_and_commits`.
#[expect(unsafe_code, reason = "Stages M19 C-ABI background display items.")]
fn stage_multi_field_bg() {
    // SAFETY: Valid static slices.
    unsafe {
        coblang_rt_screen_stage_display_item(
            -1,
            -1,
            0,
            1,
            1,
            1,
            1,
            ScreenAttrFlags::BELL.bits(),
            -1,
            -1,
            0,
            0,
            0,
            ptr::null(),
            0,
        );
        coblang_rt_screen_stage_display_item(
            -1,
            -1,
            0,
            1,
            1,
            1,
            2,
            0,
            -1,
            -1,
            0,
            2,
            0,
            b"PR".as_ptr(),
            2,
        );
        coblang_rt_screen_stage_display_item(
            -1,
            -1,
            0,
            1,
            1,
            1,
            5,
            0,
            -1,
            -1,
            0,
            2,
            2,
            [0_u8; 2].as_ptr(),
            2,
        );
    }
}

/// Stages background display items and two constrained editable fields for multi-field `ACCEPT`.
///
/// # Arguments
///
/// * `f1` - First editable field buffer.
/// * `a4` - Serialized spec for `f1`.
/// * `f2` - Second editable field buffer.
/// * `n4` - Serialized spec for `f2`.
#[expect(unsafe_code, reason = "Stages M19 C-ABI edit items.")]
fn stage_multi_field_form(f1: &mut [u8; 4], a4: &[u8], f2: &mut [u8; 4], n4: &[u8]) {
    stage_multi_field_bg();
    let f1_flags = ScreenAttrFlags::FULL.bits()
        | ScreenAttrFlags::ZERO_FILL.bits()
        | ScreenAttrFlags::PROMPT.bits();
    let f2_flags = ScreenAttrFlags::REQUIRED.bits()
        | ScreenAttrFlags::AUTO.bits()
        | ScreenAttrFlags::SECURE.bits();
    // SAFETY: Valid stack buffers.
    unsafe {
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            1,
            1,
            10,
            f1_flags,
            0,
            -1,
            -1,
            -1,
            4,
            1,
            f1.as_ptr(),
            4,
            f1.as_mut_ptr(),
            4,
            a4.as_ptr(),
            a4.len(),
        );
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            2,
            1,
            1,
            f2_flags,
            0,
            -1,
            -1,
            i32::from(b'.'),
            4,
            0,
            ptr::null(),
            0,
            f2.as_mut_ptr(),
            4,
            n4.as_ptr(),
            n4.len(),
        );
    }
}

/// Exercises multi-field interactive editing (`Insert`, `Home`/`End`, `AltLeft`/`AltRight`, `Backspace`/`Delete`/`AltDelete`,
///
/// `Tab`/`BackTab`, `REQUIRED`, `FULL`, `AUTO`, `ZERO-FILL`, `PROMPT`, `SECURE`, numeric commits, and `CURSOR` registers).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M19 C-ABI multi-field `ACCEPT` entrypoints."
)]
fn m19_multi_field_editor_constraints_and_commits() -> Result<()> {
    let _g = lock_m19();
    reset_screen_runtime_state();
    let a4 = alpha_spec(4);
    let n4 = signed_num_spec()?;
    let mut f1 = *b" A\x01 ";
    let mut f2 = *b"0000";
    let mut cur6 = *b"002002";
    let mut crt4 = [0_u8; 4];
    let mut cob_crt = [0_u8; 4];
    let mut out_fc = 0_i64;

    coblang_rt_screen_begin_stmt();
    stage_multi_field_form(&mut f1, &a4, &mut f2, &n4);

    push_test_screen_keys([
        KeyEvent::BackTab,
        KeyEvent::Home,
        KeyEvent::Home,
        KeyEvent::End,
        KeyEvent::End,
        KeyEvent::AltLeft,
        KeyEvent::AltRight,
        KeyEvent::Enter,
        KeyEvent::AltDelete,
        KeyEvent::Insert,
        KeyEvent::Char('W'),
        KeyEvent::Char('X'),
        KeyEvent::Char('Y'),
        KeyEvent::Char('Z'),
        KeyEvent::Home,
        KeyEvent::Char('!'),
        KeyEvent::Insert,
        KeyEvent::End,
        KeyEvent::Right,
        KeyEvent::Left,
        KeyEvent::Tab,
        KeyEvent::Char('A'),
        KeyEvent::Char('0'),
        KeyEvent::Char('0'),
        KeyEvent::Char('0'),
        KeyEvent::Char('0'),
        KeyEvent::Home,
        KeyEvent::Char('-'),
        KeyEvent::Char('1'),
        KeyEvent::Char('.'),
        KeyEvent::Char('2'),
    ]);
    // SAFETY: Stack pointers.
    unsafe {
        assert_eq!(
            coblang_rt_screen_execute_accept(
                0,
                0,
                &raw mut out_fc,
                cur6.as_mut_ptr(),
                6,
                crt4.as_mut_ptr(),
                4,
                cob_crt.as_mut_ptr(),
            ),
            0
        );
    }
    assert_eq!(&f1, b"WXYZ");
    assert!(out_fc >= 1);
    Ok(())
}

/// Stages three editable fields for `m19_focus_termination_and_cbl_window_subroutines`.
///
/// # Arguments
///
/// * `d1` - First field buffer.
/// * `a2` - Spec for `d1`.
/// * `d2` - Second field buffer.
/// * `n4` - Spec for `d2`.
#[expect(unsafe_code, reason = "Stages M19 C-ABI edit items.")]
fn stage_three_focus_fields(d1: &mut [u8; 2], a2: &[u8], d2: &mut [u8; 4], n4: &[u8]) {
    let auto_req = ScreenAttrFlags::AUTO.bits() | ScreenAttrFlags::REQUIRED.bits();
    // SAFETY: Stack pointers.
    unsafe {
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            1,
            1,
            1,
            auto_req,
            0,
            -1,
            -1,
            -1,
            2,
            1,
            d1.as_ptr(),
            2,
            d1.as_mut_ptr(),
            2,
            a2.as_ptr(),
            a2.len(),
        );
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            2,
            1,
            1,
            0,
            0,
            -1,
            -1,
            -1,
            4,
            0,
            ptr::null(),
            0,
            d2.as_mut_ptr(),
            4,
            n4.as_ptr(),
            n4.len(),
        );
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            3,
            1,
            1,
            ScreenAttrFlags::ZERO_FILL.bits(),
            0,
            -1,
            -1,
            -1,
            2,
            0,
            ptr::null(),
            0,
            ptr::null_mut(),
            0,
            ptr::null(),
            0,
        );
    }
}

/// Exercises `ACCEPT` focus/termination paths (`initial_field_cursor`, `AUTO` advance, blank `REQUIRED`, duplicate `.`, `Function`/`Eof`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M19 C-ABI focus/termination and `CBL_*` subroutines."
)]
fn m19_focus_termination_and_cbl_window_subroutines() -> Result<()> {
    let _g = lock_m19();
    reset_screen_runtime_state();
    let a2 = alpha_spec(2);
    let n4 = signed_num_spec()?;
    let mut d1 = *b"AB";
    let mut d2 = *b"0000";
    let mut cur4 = *b"0101";

    coblang_rt_screen_begin_stmt();
    stage_three_focus_fields(&mut d1, &a2, &mut d2, &n4);
    push_test_screen_keys([
        KeyEvent::Backspace,
        KeyEvent::Delete,
        KeyEvent::Up,
        KeyEvent::Char('X'),
        KeyEvent::Char('Y'),
        KeyEvent::Char('.'),
        KeyEvent::Char('.'),
        KeyEvent::Char('-'),
        KeyEvent::Function(1),
    ]);
    // SAFETY: Stack pointers.
    unsafe {
        assert_eq!(
            coblang_rt_screen_execute_accept(
                0,
                2,
                ptr::null_mut(),
                cur4.as_mut_ptr(),
                4,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            ),
            1
        );
    }
    Ok(())
}

/// Exercises 4-digit `CURSOR` decoding and `CBL_GC_SET_SCR_SIZE` / `CBL_GET_CSR_POS` / `CBL_GC_WINDOW`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M19 C-ABI `CURSOR` and `CBL_*` subroutines."
)]
fn m19_cbl_window_and_cursor_subroutines() {
    let _g = lock_m19();
    reset_screen_runtime_state();
    let a2 = alpha_spec(2);
    let mut d1 = *b"AB";
    let mut cur4: [u8; 4];

    for (c_bytes, key) in [
        (*b"0101", KeyEvent::Tab),
        (*b"2020", KeyEvent::Eof),
        (*b"XXXX", KeyEvent::Up),
    ] {
        cur4 = c_bytes;
        coblang_rt_screen_begin_stmt();
        // SAFETY: Stack pointers.
        unsafe {
            coblang_rt_screen_stage_edit_item(
                -1,
                -1,
                0,
                1,
                1,
                1,
                1,
                ScreenAttrFlags::ZERO_FILL.bits(),
                0,
                -1,
                -1,
                -1,
                2,
                0,
                ptr::null(),
                0,
                d1.as_mut_ptr(),
                2,
                a2.as_ptr(),
                a2.len(),
            );
            push_test_screen_keys([key]);
            let _ignored = coblang_rt_screen_execute_accept(
                0,
                0,
                ptr::null_mut(),
                cur4.as_mut_ptr(),
                4,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            );
        }
    }

    assert_eq!(CBL_GC_SET_SCR_SIZE(-5, 80), 0);
    assert_eq!(CBL_GC_SET_SCR_SIZE(25, 80), 0);
    let mut csr = [0_u8; 2];
    // SAFETY: Null & valid 2-byte/16-byte/360-byte buffers.
    unsafe {
        assert_eq!(CBL_GET_CSR_POS(ptr::null_mut()), -1);
        assert_eq!(CBL_GET_CSR_POS(csr.as_mut_ptr()), 0);
        assert_eq!(CBL_GC_WINDOW(ptr::null(), csr.as_mut_ptr()), -1);
        assert_eq!(CBL_GC_WINDOW(b"01".as_ptr(), ptr::null_mut()), -1);

        let mut parms = [0_u8; 16];
        for (slot, v) in parms
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip([0_i16, 2, 3, 10, 20, 7, 0, 0])
        {
            *slot = v.to_ne_bytes();
        }
        assert_eq!(CBL_GC_WINDOW(b"01".as_ptr(), parms.as_mut_ptr()), 0);
        assert_eq!(CBL_GC_WINDOW(b"01".as_ptr(), parms.as_mut_ptr()), 0);
        let mut list = [0_u8; 360];
        assert_eq!(CBL_GC_WINDOW(b"08".as_ptr(), list.as_mut_ptr()), 0);
        for m in [b"03", b"04", b"05", b"06", b"07", b"02", b"99", b"\xff\xff"] {
            let _ignored = CBL_GC_WINDOW(m.as_ptr(), parms.as_mut_ptr());
        }
        for m in [b"02", b"03", b"04", b"05", b"06", b"07"] {
            assert_eq!(CBL_GC_WINDOW(m.as_ptr(), parms.as_mut_ptr()), 1);
        }
    }
}

/// Covers all 8 COBOL color codes and `(stdout_fd, stdin_fd)` TTY branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Tests M19 C-ABI color/TTY branches.")]
fn m19_color_codes_and_tty_fd_branches() {
    let _g = lock_m19();
    reset_screen_runtime_state();

    let pty_fd = open_test_tty_fd();
    assert!(!coblang_rt::screen_abi::should_write_live_tty(-1, -1));
    // SAFETY: Serialized under `lock_m19()`; `COBLANG_HEADLESS_PTY` is restored immediately.
    unsafe {
        std::env::set_var("COBLANG_HEADLESS_PTY", "1");
        assert!(coblang_rt::screen_abi::should_write_live_tty(-1, -1));
        std::env::remove_var("COBLANG_HEADLESS_PTY");
    }
    // SAFETY: Valid pointers and character-device/PTY descriptor.
    unsafe {
        for &(in_fd, out_fd) in &[(-1, -1), (pty_fd, -1), (-1, pty_fd)] {
            set_test_stdio_fds(in_fd, out_fd);
            coblang_rt_screen_begin_stmt();
            for col_c in 0..8_i32 {
                coblang_rt_screen_stage_display_item(
                    -1,
                    -1,
                    0,
                    1,
                    1,
                    1,
                    1,
                    0,
                    col_c,
                    7 - col_c,
                    0,
                    2,
                    1,
                    b"X".as_ptr(),
                    0,
                );
            }
            let _ignored = coblang_rt_screen_execute_display(
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            );
            push_test_screen_keys([KeyEvent::Enter]);
            coblang_rt_screen_begin_stmt();
            let _ignored = coblang_rt_screen_execute_accept(
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            );
        }
        close_test_fd(pty_fd);
        set_test_stdio_fds(0, 1);
    }
}

/// Covers zero-length slice pointers, `dst_len == 0` / empty `dst_spec` commits, trailing `-` numeric commit, and word jumps.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
#[expect(unsafe_code, reason = "Tests M19 C-ABI pointer and word-jump edges.")]
fn m19_zero_len_pointer_and_word_jump_edges() -> Result<()> {
    let _g = lock_m19();
    reset_screen_runtime_state();
    set_test_stdio_fds(-1, -1);
    let n4 = signed_num_spec()?;
    let a6 = alpha_spec(6);
    let mut dst_n = *b"0000";
    let mut dst_a = *b"AB  CD";

    // SAFETY: Stack pointers.
    unsafe {
        coblang_rt_screen_begin_stmt();
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            1,
            1,
            1,
            0,
            0,
            -1,
            -1,
            -1,
            6,
            1,
            dst_a.as_ptr(),
            6,
            dst_a.as_mut_ptr(),
            0,
            a6.as_ptr(),
            a6.len(),
        );
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            2,
            1,
            1,
            0,
            0,
            -1,
            -1,
            -1,
            2,
            0,
            b"X".as_ptr(),
            0,
            dst_a.as_mut_ptr(),
            2,
            b"X".as_ptr(),
            0,
        );
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            3,
            1,
            1,
            0,
            0,
            -1,
            -1,
            -1,
            4,
            0,
            ptr::null(),
            0,
            dst_n.as_mut_ptr(),
            4,
            n4.as_ptr(),
            n4.len(),
        );
        push_test_screen_keys([
            KeyEvent::AltRight,
            KeyEvent::Left,
            KeyEvent::AltLeft,
            KeyEvent::Down,
            KeyEvent::Down,
            KeyEvent::Char('1'),
            KeyEvent::Char('2'),
            KeyEvent::Char('-'),
            KeyEvent::PageUp,
        ]);
        let _ignored = coblang_rt_screen_execute_accept(
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
        );
    }
    set_test_stdio_fds(0, 1);
    Ok(())
}

/// Covers `FULL` blank & numeric commits, `Home`/`Left`/`Right`/`Backspace`/`AltLeft`/`AltRight` boundaries, and blank `initial_field_cursor`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Tests M19 C-ABI `FULL` and boundary keys.")]
fn m19_full_field_and_nav_boundary_edges() -> Result<()> {
    let _g = lock_m19();
    reset_screen_runtime_state();
    set_test_stdio_fds(-1, -1);
    let a4 = alpha_spec(4);
    let n4 = signed_num_spec()?;
    let mut dst_a = *b"    ";
    let mut dst_n = *b"0000";
    let mut bad2 = *b"00";

    coblang_rt_screen_begin_stmt();
    // SAFETY: Stack pointers.
    unsafe {
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            1,
            1,
            5,
            ScreenAttrFlags::FULL.bits(),
            0,
            -1,
            -1,
            -1,
            4,
            0,
            ptr::null(),
            0,
            dst_a.as_mut_ptr(),
            4,
            a4.as_ptr(),
            a4.len(),
        );
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            2,
            1,
            1,
            ScreenAttrFlags::FULL.bits(),
            0,
            -1,
            -1,
            -1,
            4,
            0,
            ptr::null(),
            0,
            dst_n.as_mut_ptr(),
            4,
            n4.as_ptr(),
            n4.len(),
        );
        push_test_screen_keys([
            KeyEvent::Home,
            KeyEvent::Left,
            KeyEvent::Backspace,
            KeyEvent::Right,
            KeyEvent::AltLeft,
            KeyEvent::Char('A'),
            KeyEvent::Home,
            KeyEvent::AltRight,
            KeyEvent::Home,
            KeyEvent::Char('A'),
            KeyEvent::Char('B'),
            KeyEvent::Char('C'),
            KeyEvent::Char('D'),
            KeyEvent::Home,
            KeyEvent::AltRight,
            KeyEvent::Home,
            KeyEvent::AltDelete,
            KeyEvent::Tab,
            KeyEvent::Char('3'),
            KeyEvent::Char('4'),
            KeyEvent::End,
            KeyEvent::Right,
            KeyEvent::Enter,
        ]);
        assert_eq!(
            coblang_rt_screen_execute_accept(
                0,
                1,
                ptr::null_mut(),
                bad2.as_mut_ptr(),
                2,
                bad2.as_mut_ptr(),
                2,
                ptr::null_mut(),
            ),
            0
        );
    }
    set_test_stdio_fds(0, 1);
    Ok(())
}

/// Covers same-row out-of-bounds `CURSOR` (`"0102"` & `"0109"`), `cursor_reg_len == 2`, and `Escape`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M19 C-ABI `CURSOR` register bounds and `Escape`."
)]
fn m19_same_row_cursor_bounds_and_escape() {
    let _g = lock_m19();
    reset_screen_runtime_state();
    set_test_stdio_fds(-1, -1);
    let a4 = alpha_spec(4);
    let mut dst_a = *b"    ";
    let mut bad2 = *b"00";
    let mut cur4: [u8; 4];

    coblang_rt_screen_begin_stmt();
    // SAFETY: Stack pointers.
    unsafe {
        coblang_rt_screen_stage_edit_item(
            -1,
            -1,
            0,
            1,
            1,
            1,
            5,
            0,
            0,
            -1,
            -1,
            -1,
            4,
            0,
            ptr::null(),
            0,
            dst_a.as_mut_ptr(),
            4,
            a4.as_ptr(),
            a4.len(),
        );
        push_test_screen_keys([KeyEvent::Escape]);
        assert_eq!(
            coblang_rt_screen_execute_accept(
                0,
                0,
                ptr::null_mut(),
                bad2.as_mut_ptr(),
                2,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            ),
            1
        );
    }
    for c_str in [*b"0102", *b"0109"] {
        cur4 = c_str;
        coblang_rt_screen_begin_stmt();
        // SAFETY: Stack pointers.
        unsafe {
            coblang_rt_screen_stage_edit_item(
                -1,
                -1,
                0,
                1,
                1,
                1,
                5,
                0,
                0,
                -1,
                -1,
                -1,
                4,
                0,
                ptr::null(),
                0,
                dst_a.as_mut_ptr(),
                4,
                a4.as_ptr(),
                a4.len(),
            );
            push_test_screen_keys([KeyEvent::Escape]);
            assert_eq!(
                coblang_rt_screen_execute_accept(
                    0,
                    0,
                    ptr::null_mut(),
                    cur4.as_mut_ptr(),
                    4,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                ),
                1
            );
        }
    }
    set_test_stdio_fds(0, 1);
}

#[cfg(windows)]
/// Simulated Win32 handle kind on [`MockScreenBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MockHandleKind {
    /// Non-pipe console or character device handle.
    NonPipe,
    /// Anonymous or named Win32 pipe handle.
    Pipe,
}

#[cfg(windows)]
/// Configurable mock [`coblang_rt::screen_abi::win32_test_support::Win32ScreenIoBackend`] for headless CI branch coverage.
struct MockScreenBackend {
    /// Simulated stdout console mode.
    out_con: Option<u32>,
    /// Simulated stdin console mode.
    in_con: Option<u32>,
    /// Simulated `_get_osfhandle` return value.
    raw_h: isize,
    /// Simulated handle kind (`NonPipe` vs `Pipe`).
    handle_kind: MockHandleKind,
    /// Remaining empty `peek_pipe` polls before reporting ready or broken pipe.
    peek_empty_calls: std::cell::Cell<u8>,
    /// Whether `peek_pipe` reports broken pipe (`false`) vs ready byte (`true`) once `peek_empty_calls == 0`.
    peek_ok: bool,
    /// Simulated `wait_handle` result.
    wait_ok: bool,
    /// Simulated `read_one_byte` result.
    read_res: (c_int, u8),
}

#[cfg(windows)]
impl coblang_rt::screen_abi::win32_test_support::Win32ScreenIoBackend for MockScreenBackend {
    /// Returns `(1, ok, mode)` from `self.out_con`.
    fn query_stdout_console(&self) -> (usize, c_int, u32) {
        self.out_con.map_or((1, 0, 0), |m| (1, 1, m))
    }

    /// Returns `(2, ok, mode)` from `self.in_con`.
    fn query_stdin_console(&self) -> (usize, c_int, u32) {
        self.in_con.map_or((2, 0, 0), |m| (2, 1, m))
    }

    /// No-op console mode setter.
    ///
    /// # Arguments
    ///
    /// * `_handle_addr` - Ignored console handle provenance address.
    /// * `_mode` - Ignored console mode bitmask.
    fn set_console_mode(&self, _handle_addr: usize, _mode: u32) {}

    /// Returns `self.raw_h`.
    ///
    /// # Arguments
    ///
    /// * `_fd` - Ignored UCRT descriptor.
    fn osfhandle(&self, _fd: c_int) -> isize {
        self.raw_h
    }

    /// Returns `true` when `self.handle_kind == MockHandleKind::Pipe`.
    ///
    /// # Arguments
    ///
    /// * `_raw_h` - Ignored Win32 handle.
    fn is_pipe_handle(&self, _raw_h: isize) -> bool {
        self.handle_kind == MockHandleKind::Pipe
    }

    /// Decrements `peek_empty_calls` before returning `(self.peek_ok, u32::from(self.peek_ok))`.
    ///
    /// # Arguments
    ///
    /// * `_raw_h` - Ignored Win32 pipe handle.
    fn peek_pipe(&self, _raw_h: isize) -> (bool, u32) {
        let rem = self.peek_empty_calls.get();
        if rem > 0 {
            self.peek_empty_calls.set(rem - 1);
            (true, 0)
        } else {
            (self.peek_ok, u32::from(self.peek_ok))
        }
    }

    /// Returns `self.wait_ok`.
    ///
    /// # Arguments
    ///
    /// * `_raw_h` - Ignored Win32 handle.
    /// * `_wait_ms` - Ignored timeout.
    fn wait_handle(&self, _raw_h: isize, _wait_ms: u32) -> bool {
        self.wait_ok
    }

    /// Returns `self.read_res`.
    ///
    /// # Arguments
    ///
    /// * `_fd` - Ignored UCRT descriptor.
    fn read_one_byte(&self, _fd: c_int) -> (c_int, u8) {
        self.read_res
    }
}

#[cfg(windows)]
/// Exercises [`MockScreenBackend`] console VT output, invalid-fd EOF, and non-pipe wait branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
fn exercise_mock_console_and_nonpipe_branches() {
    use coblang_rt::screen_abi::win32_test_support::{ensure_vt_output_with, poll_stdin_byte_with};
    use std::cell::Cell;

    for out_con in [Some(1_u32), None] {
        ensure_vt_output_with(&MockScreenBackend {
            out_con,
            in_con: None,
            raw_h: -1,
            handle_kind: MockHandleKind::NonPipe,
            peek_empty_calls: Cell::new(0),
            peek_ok: true,
            wait_ok: true,
            read_res: (1, b'A'),
        });
    }

    assert!(matches!(
        poll_stdin_byte_with(
            -1,
            0,
            &MockScreenBackend {
                out_con: None,
                in_con: Some(3),
                raw_h: -1,
                handle_kind: MockHandleKind::NonPipe,
                peek_empty_calls: Cell::new(0),
                peek_ok: true,
                wait_ok: true,
                read_res: (0, 0),
            },
        ),
        Some(Err(_))
    ));

    assert!(
        poll_stdin_byte_with(
            0,
            5,
            &MockScreenBackend {
                out_con: None,
                in_con: Some(3),
                raw_h: 10,
                handle_kind: MockHandleKind::NonPipe,
                peek_empty_calls: Cell::new(0),
                peek_ok: true,
                wait_ok: false,
                read_res: (1, b'X'),
            },
        )
        .is_none()
    );
    assert_eq!(
        poll_stdin_byte_with(
            0,
            -1,
            &MockScreenBackend {
                out_con: None,
                in_con: None,
                raw_h: 10,
                handle_kind: MockHandleKind::NonPipe,
                peek_empty_calls: Cell::new(0),
                peek_ok: true,
                wait_ok: true,
                read_res: (1, b'Q'),
            },
        )
        .and_then(Result::ok),
        Some(b'Q')
    );
}

#[cfg(windows)]
/// Exercises [`MockScreenBackend`] pipe polling, timeout, and broken-pipe branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
fn exercise_mock_pipe_branches() {
    use coblang_rt::screen_abi::win32_test_support::poll_stdin_byte_with;
    use std::cell::Cell;

    assert_eq!(
        poll_stdin_byte_with(
            0,
            -1,
            &MockScreenBackend {
                out_con: None,
                in_con: None,
                raw_h: 20,
                handle_kind: MockHandleKind::Pipe,
                peek_empty_calls: Cell::new(1),
                peek_ok: true,
                wait_ok: false,
                read_res: (1, b'P'),
            },
        )
        .and_then(Result::ok),
        Some(b'P')
    );
    assert!(
        poll_stdin_byte_with(
            0,
            0,
            &MockScreenBackend {
                out_con: None,
                in_con: None,
                raw_h: 20,
                handle_kind: MockHandleKind::Pipe,
                peek_empty_calls: Cell::new(2),
                peek_ok: true,
                wait_ok: false,
                read_res: (1, b'P'),
            },
        )
        .is_none()
    );
    assert_eq!(
        poll_stdin_byte_with(
            0,
            5_000,
            &MockScreenBackend {
                out_con: None,
                in_con: None,
                raw_h: 20,
                handle_kind: MockHandleKind::Pipe,
                peek_empty_calls: Cell::new(1),
                peek_ok: true,
                wait_ok: false,
                read_res: (1, b'Q'),
            },
        )
        .and_then(Result::ok),
        Some(b'Q')
    );
    assert!(matches!(
        poll_stdin_byte_with(
            0,
            5,
            &MockScreenBackend {
                out_con: None,
                in_con: None,
                raw_h: 20,
                handle_kind: MockHandleKind::Pipe,
                peek_empty_calls: Cell::new(0),
                peek_ok: false,
                wait_ok: false,
                read_res: (0, 0),
            },
        ),
        Some(Err(_))
    ));
}

#[cfg(windows)]
/// Exercises every `Kernel32ScreenIoBackend`, console, pipe, wait-handle, timeout, and EOF branch on Windows.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn win32_screen_console_and_pipe_branches() {
    use coblang_rt::screen_abi::win32_test_support::{
        Kernel32ScreenIoBackend, Win32ScreenIoBackend as _, poll_stdin_byte,
    };

    #[expect(
        unsafe_code,
        reason = "Audited `kernel32` `CreateEventW` and `CloseHandle` declarations for waitable-handle branch tests."
    )]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Creates an unnamed manual-reset or auto-reset Win32 event object.
        ///
        /// # Arguments
        ///
        /// * `lpEventAttributes` - Optional security attributes (`null`).
        /// * `bManualReset` - Non-zero for manual-reset event.
        /// * `bInitialState` - Non-zero if initially signaled.
        /// * `lpName` - Optional event name (`null`).
        fn CreateEventW(
            lpEventAttributes: *mut core::ffi::c_void,
            bManualReset: i32,
            bInitialState: i32,
            lpName: *const u16,
        ) -> *mut core::ffi::c_void;
        /// Closes an open Win32 object handle.
        ///
        /// # Arguments
        ///
        /// * `hObject` - Open Win32 handle.
        fn CloseHandle(hObject: *mut core::ffi::c_void) -> i32;
    }

    let _g = lock_m19();
    Kernel32ScreenIoBackend.set_console_mode(0, 0);
    assert!(!Kernel32ScreenIoBackend.is_pipe_handle(0));
    assert!(!Kernel32ScreenIoBackend.wait_handle(0, 0));
    let _ignored = fd_is_tty(-1);
    let _ignored = fd_is_tty(0);

    #[expect(
        unsafe_code,
        reason = "Creates signaled and unsignaled anonymous Win32 events and closes them immediately."
    )]
    // SAFETY: Anonymous unnamed Win32 event handles are closed before scope exit.
    unsafe {
        let ev_sig = CreateEventW(ptr::null_mut(), 1, 1, ptr::null());
        let ev_unsig = CreateEventW(ptr::null_mut(), 1, 0, ptr::null());
        assert!(!ev_sig.is_null());
        assert!(!ev_unsig.is_null());
        assert!(Kernel32ScreenIoBackend.wait_handle(ev_sig as isize, 0));
        assert!(!Kernel32ScreenIoBackend.wait_handle(ev_unsig as isize, 0));
        let _ignored = CloseHandle(ev_sig);
        let _ignored = CloseHandle(ev_unsig);
    }

    exercise_mock_console_and_nonpipe_branches();
    exercise_mock_pipe_branches();

    let mut la = std::collections::VecDeque::new();
    la.push_back(b'Z');
    assert_eq!(
        poll_stdin_byte(-1, &mut la, 0).and_then(Result::ok),
        Some(b'Z')
    );
    let _ignored = poll_stdin_byte(-1, &mut la, 0);

    let (rfd, wfd) = open_test_pipe_fds();
    assert!(poll_stdin_byte(rfd, &mut la, 0).is_none());
    write_test_fd(wfd, b"K");
    assert_eq!(
        poll_stdin_byte(rfd, &mut la, 10).and_then(Result::ok),
        Some(b'K')
    );
    close_test_fd(wfd);
    assert!(matches!(poll_stdin_byte(rfd, &mut la, 10), Some(Err(_))));
    close_test_fd(rfd);
}
