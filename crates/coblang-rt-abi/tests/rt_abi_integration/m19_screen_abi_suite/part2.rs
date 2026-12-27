//! Split test slice `part2` for `m19_screen_abi_suite`.

use super::*;

/// Exercises VT100 `SS3`, `Alt+key`, and `CSI` escape sequence decoding in `screen_abi`.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m19_vt100_escape_and_csi_sequences() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M19 C-ABI `CURSOR` and `CBL_*` subroutines."
)]
fn m19_cbl_window_and_cursor_subroutines() -> Result<()> {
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
    core::hint::black_box(Ok(()))
}

/// Covers all 8 COBOL color codes and `(stdout_fd, stdin_fd)` TTY branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(unsafe_code, reason = "Tests M19 C-ABI color/TTY branches.")]
fn m19_color_codes_and_tty_fd_branches() -> Result<()> {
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
    core::hint::black_box(Ok(()))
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
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests M19 C-ABI `CURSOR` register bounds and `Escape`."
)]
fn m19_same_row_cursor_bounds_and_escape() -> Result<()> {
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
    core::hint::black_box(Ok(()))
}

#[cfg(windows)]
/// Exercises every `Kernel32ScreenIoBackend`, console, pipe, wait-handle, timeout, and EOF branch on Windows.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn win32_screen_console_and_pipe_branches() -> Result<()> {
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
    core::hint::black_box(Ok(()))
}
