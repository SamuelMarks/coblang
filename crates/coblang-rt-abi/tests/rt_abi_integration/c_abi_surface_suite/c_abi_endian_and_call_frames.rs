//! Split test slice `c_abi_endian_and_call_frames` for `c_abi_surface_suite`.

use super::*;

/// Exercises filesystem error paths, ASCII sleep durations, write-only `CBL_READ_FILE`, and signal `SYSTEM`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn c_abi_edge_branches_cbl_fs_sleep_and_system() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let valid_f = format!("{}/ok.dat\0", dir.display());
    let missing_f = format!("{}/missing_999.dat\0", dir.display());
    let bad_dir_f = c"/nonexistent_coblang_dir_999/x.dat";
    fs::write(dir.join("ok.dat"), b"ABCD")?;

    #[expect(
        unsafe_code,
        reason = "Testing `CBL_*` / `C$*` error and signal branches."
    )]
    // SAFETY: Stack buffers and scratch paths remain valid throughout.
    unsafe {
        let mut finfo = [0_u8; 16];
        assert_eq!(C_FILEINFO(missing_f.as_ptr(), finfo.as_mut_ptr()), 1);
        assert_eq!(CBL_COPY_FILE(missing_f.as_ptr(), valid_f.as_ptr()), -1);
        assert_eq!(CBL_RENAME_FILE(missing_f.as_ptr(), valid_f.as_ptr()), -1);
        assert_eq!(CBL_DELETE_FILE(missing_f.as_ptr()), -1);
        let flag_low_d = b'd';
        assert_eq!(C_DELETE(missing_f.as_ptr(), &raw const flag_low_d), 1);
        assert_eq!(CBL_GET_CURRENT_DIR(0, 16, core::ptr::null_mut()), -1);
        assert_eq!(CBL_CHANGE_DIR(missing_f.as_ptr()), -1);
        assert_eq!(CBL_CREATE_DIR(bad_dir_f.as_ptr().cast::<u8>()), -1);
        assert_eq!(CBL_DELETE_DIR(missing_f.as_ptr()), -1);

        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame {
                param_sizes: vec![2],
                ..ActiveModuleFrame::default()
            });
        });
        assert_eq!(CBL_OC_NANOSLEEP(b"0 ".as_ptr()), 0);
        assert_eq!(CBL_OC_NANOSLEEP([0xFF_u8, 0xFF].as_ptr()), 0);
        assert_eq!(C_SLEEP(b"0 ".as_ptr()), 0);
        assert_eq!(C_SLEEP([0xFF_u8, 0xFF].as_ptr()), 0);
        let neg_idx = -1_i32;
        assert_eq!(C_PARAMSIZE(&raw const neg_idx), -1);
        cob_tidy();

        let access_write_only = 2_u8;
        let mut wo_handle = [0_u8; 4];
        let off8 = 0_u64.to_ne_bytes();
        let mut rbuf = [0_u8; 4];
        assert_eq!(
            CBL_OPEN_FILE(
                valid_f.as_ptr(),
                &raw const access_write_only,
                core::ptr::null(),
                core::ptr::null(),
                wo_handle.as_mut_ptr(),
            ),
            0
        );
        let mut wo_cnt = 2_u32.to_ne_bytes();
        assert_eq!(
            CBL_READ_FILE(
                wo_handle.as_ptr(),
                off8.as_ptr(),
                wo_cnt.as_mut_ptr(),
                core::ptr::null(),
                rbuf.as_mut_ptr(),
            ),
            30
        );
        assert_eq!(CBL_CLOSE_FILE(wo_handle.as_ptr()), 0);
        assert_eq!(SYSTEM(c"kill -9 $$".as_ptr().cast::<u8>()), 1);
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `CBL_NOR`, `C_GETPID`, and `C_PRINTABLE`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn c_abi_printable_getpid_and_nor() -> Result<()> {
    let _g = serial_guard();
    #[expect(unsafe_code, reason = "Testing `CBL_NOR`, `C_GETPID`, `C_PRINTABLE`.")]
    // SAFETY: Stack buffers match target C-ABI preconditions.
    unsafe {
        assert_ne!(C_GETPID(), 0);
        let src = [0xF0_u8, 0x00];
        let mut dst = [0x0F_u8, 0x00];
        assert_eq!(CBL_NOR(src.as_ptr(), dst.as_mut_ptr(), 2), 0);
        assert_eq!(dst, [0x00, 0xFF]);

        assert_eq!(C_PRINTABLE(core::ptr::null_mut(), core::ptr::null()), -1);
        let mut p_nul = [0x01_u8, b'B', b'C', 0];
        assert_eq!(C_PRINTABLE(p_nul.as_mut_ptr(), core::ptr::null()), 0);
        assert_eq!(p_nul, [b'.', b'B', b'C', 0]);
        let repl_q = b'?';
        let mut p_raw = [0x00_u8, b'X', 0x7F_u8];
        let meta_pr = [
            p_raw.as_mut_ptr() as u64,
            3_u64,
            (&raw const repl_q) as u64,
            1_u64,
        ];
        assert_eq!(
            coblang_rt_call_invoke(
                c"parent".as_ptr(),
                b"C$PRINTABLE".as_ptr(),
                11,
                0,
                2,
                meta_pr.as_ptr(),
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(p_raw, [b'?', b'X', b'?']);
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies sized and endian-aware `C$NARG`, `C$PARAMSIZE`, and `C$CALLEDBY` dispatch.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn c_abi_sized_endian_introspection_dispatch() -> Result<()> {
    let _g = serial_guard();
    #[expect(unsafe_code, reason = "Testing sized `C$*` dispatch.")]
    // SAFETY: Stack buffers hold 8 valid bytes for every width/endian combination.
    unsafe {
        let mut n_buf = [0_u8; 8];
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "C$NARG",
                &[0],
                &[4],
                &[0]
            ),
            Some(-1)
        );
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "C$PARAMSIZE",
                &[0],
                &[4],
                &[0]
            ),
            Some(-1)
        );
        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame {
                module_name: String::from("caller"),
                ..ActiveModuleFrame::default()
            });
            st.module_stack.push(ActiveModuleFrame {
                module_name: String::from("callee"),
                param_ptrs: vec![1, 2],
                param_sizes: vec![9, 5],
                ..ActiveModuleFrame::default()
            });
        });
        for (w, be, idx_bytes) in [
            (1_usize, 0_u8, [1_u8, 0, 0, 0, 0, 0, 0, 0]),
            (2, 0, {
                let [a, b] = 1_i16.to_ne_bytes();
                [a, b, 0, 0, 0, 0, 0, 0]
            }),
            (2, 1, [0, 1, 0, 0, 0, 0, 0, 0]),
            (4, 0, {
                let [a, b, c, d] = 1_i32.to_ne_bytes();
                [a, b, c, d, 0, 0, 0, 0]
            }),
            (4, 1, [0, 0, 0, 1, 0, 0, 0, 0]),
            (8, 0, 1_i64.to_ne_bytes()),
            (8, 1, 1_i64.to_be_bytes()),
        ] {
            assert_eq!(
                coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                    "C$NARG",
                    &[n_buf.as_mut_ptr() as usize],
                    &[w],
                    &[be]
                ),
                Some(0)
            );
            assert_eq!(
                coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                    "C$PARAMSIZE",
                    &[idx_bytes.as_ptr() as usize],
                    &[w],
                    &[be]
                ),
                Some(9)
            );
        }
        let mut cb_buf = *b"XXXXXX";
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "C$CALLEDBY",
                &[cb_buf.as_mut_ptr() as usize],
                &[6],
                &[0]
            ),
            Some(1)
        );
        assert_eq!(&cb_buf, b"caller");
        let mut cb2 = *b"XXXXXX";
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "C$CALLEDBY",
                &[cb2.as_mut_ptr() as usize, 6],
                &[6, 4],
                &[0, 0]
            ),
            Some(1)
        );
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `coblang_rt_get_call_param`, `coblang_rt_current_narg`, `coblang_rt_copy_cli_arg`, and `coblang_rt_cancel_by_slice`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn c_abi_m11_params_chaining_and_cancel() -> Result<()> {
    let _g = serial_guard();
    #[expect(unsafe_code, reason = "Testing M11 parameter/chaining/cancel helpers.")]
    // SAFETY: Stack buffers remain valid throughout.
    unsafe {
        let a0 = c"prog";
        let a1 = c"HELLO";
        let argv = [a0.as_ptr(), a1.as_ptr()];
        cob_init_nomain(2, argv.as_ptr());
        assert_eq!(coblang_rt_current_narg(), 1);

        let mut ch_buf = [0_u8; 3];
        assert_eq!(coblang_rt_copy_cli_arg(9, ch_buf.as_mut_ptr(), 3), -1);
        assert_eq!(coblang_rt_copy_cli_arg(1, core::ptr::null_mut(), 0), 0);
        assert_eq!(coblang_rt_copy_cli_arg(1, core::ptr::null_mut(), 3), 3);
        assert_eq!(coblang_rt_copy_cli_arg(1, ch_buf.as_mut_ptr(), 3), 3);
        assert_eq!(&ch_buf, b"HEL");

        let mut out_sz = 99_u64;
        assert!(coblang_rt_get_call_param(0, &raw mut out_sz).is_null());
        assert_eq!(out_sz, 0);
        assert!(coblang_rt_get_call_param(0, core::ptr::null_mut()).is_null());

        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame {
                module_name: String::from("SUB"),
                param_ptrs: vec![0x1234],
                param_sizes: vec![8],
                ..ActiveModuleFrame::default()
            });
        });
        assert_eq!(coblang_rt_current_narg(), 1);
        assert_eq!(
            coblang_rt_get_call_param(0, &raw mut out_sz) as usize,
            0x1234
        );
        assert_eq!(out_sz, 8);
        cob_tidy();

        coblang_rt_cancel_by_slice(core::ptr::null(), 4);
        coblang_rt_cancel_by_slice(b"SUB".as_ptr(), 0);
        coblang_rt_cancel_by_slice([b'S', b'U', b'B', 0, b' '].as_ptr(), 5);
        coblang_rt_cancel_by_slice(b"SUB ".as_ptr(), 4);
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `coblang_rt_call_invoke` across registered modules, code pointers, and negative-cache misses.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn c_abi_m11_call_invoke_registered_and_cache() -> Result<()> {
    let _g = serial_guard();
    #[expect(unsafe_code, reason = "Testing `coblang_rt_call_invoke` branches.")]
    // SAFETY: Stack buffers and registered entry symbols remain valid throughout.
    unsafe {
        register_in_binary_module("INV_SUB", ResolvedEntrySymbol::from_fn(sample_subprog));
        let mut rc_out = 0_i32;
        let inv_nul = [b'I', b'N', b'V', b'_', b'S', b'U', b'B', 0];
        assert_eq!(
            coblang_rt_call_invoke(
                c"main".as_ptr(),
                inv_nul.as_ptr(),
                8,
                2,
                0,
                core::ptr::null(),
                &raw mut rc_out
            ),
            0
        );
        assert_eq!(rc_out, 77);

        let fn_ptr = sample_subprog as *const u8;
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                fn_ptr,
                -1,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );
        for _ in 0..2 {
            assert_eq!(
                coblang_rt_call_invoke(
                    c"main".as_ptr(),
                    b"NO_MOD_999".as_ptr(),
                    10,
                    0,
                    0,
                    core::ptr::null(),
                    &raw mut rc_out
                ),
                -1
            );
        }
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `coblang_rt_call_invoke` null-target, non-empty stack, and arity-error paths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn c_abi_m11_call_invoke_error_and_arity_branches() -> Result<()> {
    let _g = serial_guard();
    #[expect(
        unsafe_code,
        reason = "Testing `coblang_rt_call_invoke` error branches."
    )]
    // SAFETY: Stack buffers and registered entry symbols remain valid throughout.
    unsafe {
        register_in_binary_module("INV_SUB", ResolvedEntrySymbol::from_fn(sample_subprog));
        let mut rc_out = 0_i32;
        assert_eq!(
            coblang_rt_call_invoke(
                c"main".as_ptr(),
                core::ptr::null(),
                -1,
                1,
                0,
                core::ptr::null(),
                &raw mut rc_out
            ),
            -1
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"main".as_ptr(),
                core::ptr::null(),
                0,
                0,
                1,
                core::ptr::null(),
                &raw mut rc_out
            ),
            -1
        );
        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame::default());
        });
        assert_eq!(
            coblang_rt_call_invoke(
                c"main".as_ptr(),
                core::ptr::null(),
                3,
                1,
                0,
                core::ptr::null(),
                &raw mut rc_out
            ),
            -1
        );
        cob_tidy();

        let seven_pairs = [0_u64; 14];
        assert_eq!(
            coblang_rt_call_invoke(
                c"main".as_ptr(),
                b"INV_SUB".as_ptr(),
                7,
                1,
                7,
                seven_pairs.as_ptr(),
                &raw mut rc_out
            ),
            -1
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                b"INV_SUB".as_ptr(),
                7,
                0,
                7,
                seven_pairs.as_ptr(),
                &raw mut rc_out
            ),
            -1
        );
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Exercises all remaining `CBL_*` bitwise arms in `try_dispatch_builtin_with_meta`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn c_abi_try_dispatch_builtin_bitwise_and_getpid_arms() -> Result<()> {
    let _g = serial_guard();
    #[expect(unsafe_code, reason = "Testing `try_dispatch_builtin_with_meta` arms.")]
    // SAFETY: Stack buffers `s` and `d` hold 2 valid bytes for every call.
    unsafe {
        let s = [0xAA_u8, 0x55];
        let mut d = [0x0F_u8, 0xF0];
        for name in [
            "CBL_AND", "CBL_OR", "CBL_NOR", "CBL_XOR", "CBL_EQ", "CBL_IMP", "CBL_NIMP",
        ] {
            assert_eq!(
                coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                    name,
                    &[s.as_ptr() as usize, d.as_mut_ptr() as usize, 2],
                    &[2, 2, 4],
                    &[0, 0, 0]
                ),
                Some(0)
            );
        }
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_NOT",
                &[d.as_mut_ptr() as usize, 2],
                &[2, 4],
                &[0, 0]
            ),
            Some(0)
        );
        assert!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta("C$GETPID", &[], &[], &[])
                .is_some()
        );
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `coblang_rt_push_call_frame`, `coblang_rt_pop_call_frame`, and `coblang_rt_raw_copy`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn c_abi_push_pop_call_frame_and_raw_copy_branches() -> Result<()> {
    let _g = serial_guard();
    #[expect(
        unsafe_code,
        reason = "Testing `coblang_rt_push_call_frame`, `pop_call_frame`, and `raw_copy`."
    )]
    // SAFETY: Stack C strings and byte arrays remain valid throughout.
    unsafe {
        with_global_runtime(|rt| rt.set_return_code(21));
        let meta = [0x10_u64, 4_u64];
        let s1 = coblang_rt_push_call_frame(c"main".as_ptr(), c"sub1".as_ptr(), 1, meta.as_ptr());
        assert_eq!(s1, 21);
        let s2 =
            coblang_rt_push_call_frame(c"sub1".as_ptr(), c"sub2".as_ptr(), 0, core::ptr::null());
        assert_eq!(s2, 21);
        let _ignored =
            coblang_rt_push_call_frame(core::ptr::null(), c"sub3".as_ptr(), 0, core::ptr::null());
        with_global_runtime(|rt| rt.set_return_code(99));
        assert_eq!(coblang_rt_pop_call_frame(s2, 0), 99);
        assert_eq!(coblang_rt_pop_call_frame(s2, 0), 99);
        assert_eq!(coblang_rt_pop_call_frame(s1, 1), 99);
        assert_eq!(with_global_runtime(|rt| rt.return_code()), 21);
        cob_tidy();
        let _ignored = coblang_rt_push_call_frame(
            core::ptr::null(),
            c"sub_empty".as_ptr(),
            0,
            core::ptr::null(),
        );
        cob_tidy();
        assert_eq!(coblang_rt_pop_call_frame(0, 0), 21);

        let src = *b"ABCD";
        let mut dst = [0_u8; 4];
        coblang_rt_raw_copy(dst.as_mut_ptr(), src.as_ptr(), 0);
        coblang_rt_raw_copy(core::ptr::null_mut(), src.as_ptr(), 4);
        coblang_rt_raw_copy(dst.as_mut_ptr(), core::ptr::null(), 4);
        coblang_rt_raw_copy(dst.as_mut_ptr(), src.as_ptr(), 4);
        assert_eq!(&dst, b"ABCD");
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `"POSIX_CLOCK_GETTIME"` and `"EXTFH"` built-in dispatch arms and pointer/size guards.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn c_abi_posix_clock_gettime_and_extfh_dispatch_coverage() -> Result<()> {
    let _g = serial_guard();
    #[expect(
        unsafe_code,
        reason = "Testing `POSIX_CLOCK_GETTIME` and `EXTFH` arms of `try_dispatch_builtin_with_meta`."
    )]
    // SAFETY: Stack buffers `ts`, `op_open`, `op_read`, and `fcd` match the supplied byte sizes.
    unsafe {
        let mut ts = [0_u64; 2];
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "POSIX_CLOCK_GETTIME",
                &[0, ts.as_mut_ptr() as usize],
                &[8, 16],
                &[0, 0],
            ),
            Some(0)
        );
        assert!(ts[0] > 0);
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "POSIX_CLOCK_GETTIME",
                &[0, 0],
                &[8, 16],
                &[0, 0],
            ),
            Some(0)
        );
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "POSIX_CLOCK_GETTIME",
                &[0, ts.as_mut_ptr() as usize],
                &[8, 8],
                &[0, 0],
            ),
            Some(0)
        );

        let op_open = [0xFA_u8, 0x00];
        let op_read = [0xFA_u8, 0xF5];
        let mut fcd = [0_u8; 4];
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "EXTFH",
                &[op_open.as_ptr() as usize, fcd.as_mut_ptr() as usize],
                &[2, 4],
                &[0, 0],
            ),
            Some(0)
        );
        assert_eq!(&fcd[..2], b"00");
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "EXTFH",
                &[op_read.as_ptr() as usize, fcd.as_mut_ptr() as usize],
                &[2],
                &[0],
            ),
            Some(0)
        );
        assert_eq!(&fcd[..2], b"10");
        for (args, sizes) in [
            ([0_usize, fcd.as_mut_ptr() as usize], [2_usize, 4]),
            ([op_open.as_ptr() as usize, 0], [2, 4]),
            (
                [op_open.as_ptr() as usize, fcd.as_mut_ptr() as usize],
                [1, 4],
            ),
            (
                [op_open.as_ptr() as usize, fcd.as_mut_ptr() as usize],
                [2, 1],
            ),
        ] {
            assert_eq!(
                coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                    "EXTFH",
                    &args,
                    &sizes,
                    &[0, 0],
                ),
                Some(0)
            );
        }
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `COBLANG_FAST_SLEEP` in `C$SLEEP` plus `CBL_GC_WINDOW`, `CBL_GC_SET_SCR_SIZE`,
/// `CBL_GET_CSR_POS`, `POSIX-ERRNO`, `POSIX_ERRNO`, and `STRERROR` dispatch arms.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cbl_screen_errno_and_fast_sleep_builtins_coverage() -> Result<()> {
    let _g = serial_guard();
    #[expect(
        unsafe_code,
        reason = "Testing `C$SLEEP`, `COBLANG_FAST_SLEEP`, and `try_dispatch_builtin_with_meta` FFI arms."
    )]
    // SAFETY: Stack buffers and environment mutations are serialized under `serial_guard`.
    unsafe {
        std::env::set_var("COBLANG_FAST_SLEEP", "1");
        assert_eq!(C_SLEEP(c"1".as_ptr().cast::<u8>()), 0);
        std::env::remove_var("COBLANG_FAST_SLEEP");

        let mut csr_buf = [0_u8; 8];
        for (name, args, sizes, modes) in [
            (
                "CBL_GC_WINDOW",
                vec![0, 0, 0, 0],
                vec![4, 4, 4, 4],
                vec![0; 4],
            ),
            ("CBL_GC_SET_SCR_SIZE", vec![24, 80], vec![4, 4], vec![1, 1]),
            (
                "CBL_GET_CSR_POS",
                vec![csr_buf.as_mut_ptr() as usize],
                vec![8],
                vec![0],
            ),
            ("POSIX_ERRNO", vec![], vec![], vec![]),
            ("STRERROR", vec![], vec![], vec![]),
        ] {
            assert!(
                coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                    name, &args, &sizes, &modes
                )
                .is_some()
            );
        }

        let mut err_i32 = [0_u8; 4];
        let mut err_msg = [0_u8; 32];
        for (args, sizes) in [
            (
                vec![err_i32.as_mut_ptr() as usize, err_msg.as_mut_ptr() as usize],
                vec![4, 32],
            ),
            (vec![0, 0], vec![4, 32]),
            (
                vec![err_i32.as_mut_ptr() as usize, err_msg.as_mut_ptr() as usize],
                vec![2, 0],
            ),
            (vec![err_i32.as_mut_ptr() as usize], vec![4]),
            (
                vec![err_i32.as_mut_ptr() as usize, err_msg.as_mut_ptr() as usize],
                vec![4, 70_000],
            ),
        ] {
            assert!(
                coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                    "POSIX-ERRNO",
                    &args,
                    &sizes,
                    &[0, 0],
                )
                .is_some()
            );
        }
        let _ignored = std::thread::spawn(coblang_rt::fileio_abi::close_all_open_connectors).join();
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `m12_abi` edge branches: `NUMVAL` empty-args salvage, `BYTE-LENGTH`/`LENGTH` on staged
/// `Decimal` argument, and `ABS` display formatting when `digits <= 0` or `scale < 0`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m12_numval_salvage_len_decimal_and_abs_display_coverage() -> Result<()> {
    use coblang_intrinsics::IntrinsicId;
    use coblang_rt::field_abi::{coblang_rt_dec_cmp, coblang_rt_dec_push_ascii};
    use coblang_rt::m12_abi::{
        coblang_rt_m12_begin, coblang_rt_m12_eval_to_dec, coblang_rt_m12_format_display_dec,
        coblang_rt_m12_pop_dec_arg,
    };

    let _g = serial_guard();
    #[expect(
        unsafe_code,
        reason = "Testing `coblang_rt_dec_push_ascii` and `coblang_rt_m12_format_display_dec` C-ABI entrypoints."
    )]
    // SAFETY: Valid ASCII slices and stack output pointers are passed to FFI entrypoints.
    unsafe {
        // 1. `NUMVAL` with zero staged arguments triggers `None => &[]` salvage fallback.
        coblang_rt_m12_begin(i32::from(IntrinsicId::Numval.to_abi_code()), 0);
        coblang_rt_m12_eval_to_dec();
        coblang_rt_dec_push_ascii(b"0".as_ptr(), 1);
        assert_eq!(coblang_rt_dec_cmp(0), 1);

        // 2. `BYTE-LENGTH` and `LENGTH` with staged `Decimal` argument.
        for id in [IntrinsicId::ByteLength, IntrinsicId::Length] {
            coblang_rt_dec_push_ascii(b"4".as_ptr(), 1);
            coblang_rt_m12_begin(i32::from(id.to_abi_code()), 0);
            coblang_rt_m12_pop_dec_arg();
            coblang_rt_m12_eval_to_dec();
            coblang_rt_dec_push_ascii(b"4".as_ptr(), 1);
            assert_eq!(coblang_rt_dec_cmp(0), 1);
        }

        // 3. `ABS` display formatting with `digits < 0`, `digits == 0`, and `scale < 0`.
        let mut out_ptr: *const u8 = core::ptr::null();
        let mut out_len: i64 = 0;
        for (digits, scale) in [(-1, 0), (0, 0), (3, -1)] {
            coblang_rt_dec_push_ascii(b"42".as_ptr(), 2);
            assert_eq!(
                coblang_rt_m12_format_display_dec(
                    1,
                    i32::from(IntrinsicId::Abs.to_abi_code()),
                    digits,
                    scale,
                    1,
                    0,
                    &raw mut out_ptr,
                    &raw mut out_len,
                ),
                0
            );
            assert!(out_len > 0);
        }
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `CBL_ALLOC_MEM` and `CBL_FREE_MEM` (null, oversize, `BY VALUE`, `BY REFERENCE`, and double-free).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cbl_alloc_and_free_mem_coverage() -> Result<()> {
    use coblang_rt::{CBL_ALLOC_MEM, CBL_FREE_MEM};

    let _g = serial_guard();
    #[expect(
        unsafe_code,
        reason = "Testing `CBL_ALLOC_MEM` and `CBL_FREE_MEM` C-ABI symbols across valid and invalid pointers."
    )]
    // SAFETY: Stack pointer slots and tracked heap blocks are passed under `serial_guard`.
    unsafe {
        assert_eq!(CBL_ALLOC_MEM(core::ptr::null_mut(), 16, 0), -1);
        let mut slot: *mut u8 = core::ptr::null_mut();
        assert_eq!(CBL_ALLOC_MEM(&raw mut slot, usize::MAX, 0), 1);

        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_ALLOC_MEM",
                &[(&raw mut slot) as usize, 16, 0],
                &[8, 8, 8],
                &[0, 1, 1],
            ),
            Some(0)
        );
        assert!(!slot.is_null());
        assert_eq!(CBL_FREE_MEM(core::ptr::null_mut()), -1);
        assert_eq!(CBL_FREE_MEM(slot), 0);

        let mut slot2: *mut u8 = core::ptr::null_mut();
        assert_eq!(CBL_ALLOC_MEM(&raw mut slot2, 16, 0), 0);
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_FREE_MEM",
                &[(&raw mut slot2) as usize],
                &[8],
                &[0],
            ),
            Some(0)
        );
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_FREE_MEM",
                &[(&raw mut slot2) as usize],
                &[8],
                &[0],
            ),
            Some(-1)
        );
        slot2 = core::ptr::null_mut();
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_FREE_MEM",
                &[(&raw mut slot2) as usize],
                &[8],
                &[0],
            ),
            Some(-1)
        );
        let mut small_byte = 1_u8;
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "CBL_FREE_MEM",
                &[(&raw mut small_byte) as usize],
                &[1],
                &[0],
            ),
            Some(-1)
        );
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies portable `/dev/null` and `/dev/zero` virtual character devices in `CBL_*_FILE`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn cbl_virtual_char_devices_abi() -> Result<()> {
    let _g = serial_guard();
    #[expect(
        unsafe_code,
        reason = "Testing `CBL_*_FILE` virtual character devices."
    )]
    // SAFETY: Stack buffers and NUL-terminated path strings remain valid for every call.
    unsafe {
        let mut details = [0xAA_u8; 24];
        assert_eq!(
            CBL_CHECK_FILE_EXIST(c"/dev/null".as_ptr().cast(), details.as_mut_ptr()),
            0
        );
        assert_eq!(&details[..8], &[0_u8; 8]);
        assert_eq!(
            CBL_CHECK_FILE_EXIST(c"/dev/zero".as_ptr().cast(), core::ptr::null_mut()),
            0
        );

        let mode_rw = 3_u8;
        let off0 = 0_u64.to_ne_bytes();
        let cnt4 = 4_u32.to_ne_bytes();
        let flag0 = 0_u8;
        let flag128 = 128_u8;
        for (dev_cstr, exp_read_rc, exp_byte) in
            [(c"/dev/null", 10_i32, 0x7F_u8), (c"/dev/zero", 0_i32, 0_u8)]
        {
            let mut h = [0_u8; 4];
            assert_eq!(
                CBL_OPEN_FILE(
                    dev_cstr.as_ptr().cast(),
                    &raw const mode_rw,
                    core::ptr::null(),
                    core::ptr::null(),
                    h.as_mut_ptr(),
                ),
                0
            );
            let mut sz_out = 99_u64.to_ne_bytes();
            let mut zcnt = 0_u32.to_ne_bytes();
            assert_eq!(
                CBL_READ_FILE(
                    h.as_ptr(),
                    sz_out.as_mut_ptr(),
                    zcnt.as_mut_ptr(),
                    &raw const flag128,
                    core::ptr::null_mut(),
                ),
                0
            );
            assert_eq!(u64::from_ne_bytes(sz_out), 0);

            let mut rbuf = [0x7F_u8; 4];
            let mut rcnt = cnt4;
            assert_eq!(
                CBL_READ_FILE(
                    h.as_ptr(),
                    off0.as_ptr(),
                    rcnt.as_mut_ptr(),
                    &raw const flag0,
                    rbuf.as_mut_ptr(),
                ),
                exp_read_rc
            );
            assert_eq!(rbuf, [exp_byte; 4]);
            assert_eq!(
                CBL_WRITE_FILE(
                    h.as_ptr(),
                    off0.as_ptr(),
                    cnt4.as_ptr(),
                    &raw const flag0,
                    b"DATA".as_ptr(),
                ),
                0
            );
            assert_eq!(CBL_FLUSH_FILE(h.as_ptr()), 0);
            assert_eq!(CBL_CLOSE_FILE(h.as_ptr()), 0);
        }
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `CALL "mkdir"` builtin directory creation and POSIX `errno` (`EEXIST = 17`, `ENOENT = 2`) latching.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cbl_posix_mkdir_builtin_errno_abi() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let new_sub = format!("{}/mk_ok\0", dir.display());
    let missing_parent_sub = format!("{}/no_parent_999/mk_fail\0", dir.display());

    #[expect(unsafe_code, reason = "Testing `MKDIR` builtin dispatch.")]
    // SAFETY: Stack buffers and NUL-terminated path strings remain valid for every call.
    unsafe {
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "mkdir",
                &[0, 0o755],
                &[0, 4],
                &[0, 1],
            ),
            Some(-1)
        );
        assert_eq!(posix_errno(core::ptr::null_mut(), 0), 2);
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "mkdir",
                &[new_sub.as_ptr() as usize, 0o755],
                &[new_sub.len(), 4],
                &[0, 1],
            ),
            Some(0)
        );
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "mkdir",
                &[new_sub.as_ptr() as usize, 0o755],
                &[new_sub.len(), 4],
                &[0, 1],
            ),
            Some(-1)
        );
        assert_eq!(posix_errno(core::ptr::null_mut(), 0), 17);
        assert_eq!(
            coblang_rt::cob_builtins_abi::try_dispatch_builtin_with_meta(
                "mkdir",
                &[missing_parent_sub.as_ptr() as usize, 0o755],
                &[missing_parent_sub.len(), 4],
                &[0, 1],
            ),
            Some(-1)
        );
        assert_eq!(posix_errno(core::ptr::null_mut(), 0), 2);
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `collect_rt_abi_build_directives` across ELF Unix, macOS, and non-Unix targets.
///
/// # Panics
///
/// Panics if any expected directive assertion fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn rt_abi_build_directives_all_targets_coverage() -> Result<()> {
    use coblang_rt::build_directives::{
        collect_rt_abi_build_directives, collect_rt_abi_build_directives_from_env,
    };

    assert_ne!(collect_rt_abi_build_directives_from_env().len(), 0);
    let linux = collect_rt_abi_build_directives("unix", "linux");
    assert!(linux.contains(&String::from("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete")));
    let macos = collect_rt_abi_build_directives("unix", "macos");
    assert_eq!(macos.len(), 3);
    let win = collect_rt_abi_build_directives("windows", "windows");
    assert_eq!(win.len(), 3);
    core::hint::black_box(Ok(()))
}
