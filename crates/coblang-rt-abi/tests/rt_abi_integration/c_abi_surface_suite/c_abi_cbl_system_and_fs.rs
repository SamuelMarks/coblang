//! Split test slice `c_abi_cbl_system_and_fs` for `c_abi_surface_suite`.

use super::*;

/// Verifies `CBL_CREATE_FILE`, `CBL_WRITE_FILE`, and `CBL_FLUSH_FILE` byte-stream write paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cbl_bytestream_create_write_and_flush_abi() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let f1 = format!("{}/a.bin\0", dir.display());
    let mut handle = [0_u8; 4];

    #[expect(unsafe_code, reason = "Testing `CBL_CREATE/WRITE/FLUSH_FILE`.")]
    // SAFETY: Scratch paths and stack buffers are valid for every call.
    unsafe {
        assert_eq!(
            CBL_CREATE_FILE(
                f1.as_ptr(),
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        assert_eq!(
            CBL_CREATE_FILE(
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
                handle.as_mut_ptr()
            ),
            30
        );
        assert_eq!(
            CBL_CREATE_FILE(
                f1.as_ptr(),
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
                handle.as_mut_ptr()
            ),
            0
        );

        let off0 = 0_u64.to_ne_bytes();
        let cnt5 = 5_u32.to_ne_bytes();
        let flag0 = 0_u8;
        let flag128 = 128_u8;
        assert_eq!(
            CBL_WRITE_FILE(
                core::ptr::null(),
                off0.as_ptr(),
                cnt5.as_ptr(),
                &raw const flag0,
                b"HELLO".as_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_WRITE_FILE(
                handle.as_ptr(),
                off0.as_ptr(),
                cnt5.as_ptr(),
                core::ptr::null(),
                core::ptr::null()
            ),
            -1
        );
        assert_eq!(
            CBL_WRITE_FILE(
                handle.as_ptr(),
                off0.as_ptr(),
                cnt5.as_ptr(),
                &raw const flag0,
                b"HELLO".as_ptr()
            ),
            0
        );
        assert_eq!(
            CBL_WRITE_FILE(
                handle.as_ptr(),
                off0.as_ptr(),
                cnt5.as_ptr(),
                &raw const flag128,
                b"WORLD".as_ptr()
            ),
            0
        );
        assert_eq!(CBL_FLUSH_FILE(core::ptr::null()), -1);
        assert_eq!(CBL_FLUSH_FILE(handle.as_ptr()), 0);
        assert_eq!(CBL_CLOSE_FILE(handle.as_ptr()), 0);
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `CBL_OPEN_FILE` and `CBL_READ_FILE` normal, size-probe (`flags=128`), and EOF paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cbl_bytestream_open_and_read_abi() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let f1 = format!("{}/a.bin\0", dir.display());
    fs::write(dir.join("a.bin"), b"HELLOWORLD")?;
    let mut handle = [0_u8; 4];

    #[expect(unsafe_code, reason = "Testing `CBL_OPEN/READ/CLOSE_FILE`.")]
    // SAFETY: Scratch paths and stack buffers are valid for every call.
    unsafe {
        let mode_rw = 3_u8;
        assert_eq!(
            CBL_OPEN_FILE(
                f1.as_ptr(),
                &raw const mode_rw,
                core::ptr::null(),
                core::ptr::null(),
                handle.as_mut_ptr()
            ),
            0
        );
        let off0 = 0_u64.to_ne_bytes();
        let flag0 = 0_u8;
        let flag128 = 128_u8;
        let mut sz_out = [0_u8; 8];
        let mut rcnt = 10_u32.to_ne_bytes();
        let mut rbuf = [0_u8; 10];
        assert_eq!(
            CBL_READ_FILE(
                core::ptr::null(),
                off0.as_ptr(),
                rcnt.as_mut_ptr(),
                &raw const flag0,
                rbuf.as_mut_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                core::ptr::null(),
                rcnt.as_mut_ptr(),
                &raw const flag128,
                rbuf.as_mut_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                sz_out.as_mut_ptr(),
                rcnt.as_mut_ptr(),
                &raw const flag128,
                rbuf.as_mut_ptr()
            ),
            0
        );
        assert_eq!(u64::from_ne_bytes(sz_out), 10);
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                off0.as_ptr(),
                rcnt.as_mut_ptr(),
                core::ptr::null(),
                rbuf.as_mut_ptr()
            ),
            0
        );
        assert_eq!(&rbuf, b"HELLOWORLD");
        let off_eof = 10_u64.to_ne_bytes();
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                off_eof.as_ptr(),
                rcnt.as_mut_ptr(),
                &raw const flag0,
                rbuf.as_mut_ptr()
            ),
            10
        );
        assert_eq!(CBL_CLOSE_FILE(handle.as_ptr()), 0);
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies 0-byte `CBL_READ_FILE`, 0-byte truncation `CBL_WRITE_FILE`, `CBL_CLOSE_FILE`, and open modes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cbl_bytestream_truncate_close_and_open_modes_abi() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let f1 = format!("{}/a.bin\0", dir.display());
    fs::write(dir.join("a.bin"), b"HELLOWORLD")?;
    let mut handle = [0_u8; 4];

    #[expect(unsafe_code, reason = "Testing `CBL_OPEN/WRITE/CLOSE_FILE` modes.")]
    // SAFETY: Scratch paths and stack buffers are valid for every call.
    unsafe {
        let mode_rw = 3_u8;
        assert_eq!(
            CBL_OPEN_FILE(
                f1.as_ptr(),
                &raw const mode_rw,
                core::ptr::null(),
                core::ptr::null(),
                handle.as_mut_ptr()
            ),
            0
        );
        let off0 = 0_u64.to_ne_bytes();
        let cnt0 = 0_u32.to_ne_bytes();
        let flag0 = 0_u8;
        let mut zcnt = 0_u32.to_ne_bytes();
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                off0.as_ptr(),
                zcnt.as_mut_ptr(),
                &raw const flag0,
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            CBL_WRITE_FILE(
                handle.as_ptr(),
                off0.as_ptr(),
                cnt0.as_ptr(),
                &raw const flag0,
                core::ptr::null()
            ),
            0
        );
        assert_eq!(CBL_CLOSE_FILE(core::ptr::null()), -1);
        assert_eq!(CBL_CLOSE_FILE(handle.as_ptr()), 0);
        assert_eq!(CBL_CLOSE_FILE(handle.as_ptr()), -1);

        for mode in [1_u8, 2_u8, 3_u8] {
            assert_eq!(
                CBL_OPEN_FILE(
                    f1.as_ptr(),
                    &raw const mode,
                    core::ptr::null(),
                    core::ptr::null(),
                    handle.as_mut_ptr()
                ),
                0
            );
            assert_eq!(CBL_CLOSE_FILE(handle.as_ptr()), 0);
        }
        assert_eq!(
            CBL_OPEN_FILE(
                f1.as_ptr(),
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
                handle.as_mut_ptr()
            ),
            -1
        );
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `CBL_CHECK_FILE_EXIST`, `CBL_COPY_FILE`, `CBL_RENAME_FILE`, `CBL_DELETE_FILE`,
/// `C_DELETE`, `C_COPY`, and `C_FILEINFO`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cbl_file_metadata_copy_rename_delete_abi() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let f1 = format!("{}/a.bin\0", dir.display());
    let f2 = format!("{}/b.bin\0", dir.display());
    let f3 = format!("{}/c.bin\0", dir.display());
    fs::write(dir.join("a.bin"), b"DATA")?;

    #[expect(
        unsafe_code,
        reason = "Testing `CBL_*` and `C$*` filesystem metadata/copy/rename/delete."
    )]
    // SAFETY: Scratch paths and stack buffers remain valid throughout.
    unsafe {
        let mut details = [0_u8; 24];
        let mut finfo = [0_u8; 16];
        assert_eq!(
            CBL_CHECK_FILE_EXIST(core::ptr::null(), core::ptr::null_mut()),
            35
        );
        assert_eq!(CBL_CHECK_FILE_EXIST(f1.as_ptr(), details.as_mut_ptr()), 0);
        assert_eq!(C_FILEINFO(f1.as_ptr(), core::ptr::null_mut()), 1);
        assert_eq!(C_FILEINFO(core::ptr::null(), finfo.as_mut_ptr()), 1);
        assert_eq!(C_FILEINFO(f1.as_ptr(), finfo.as_mut_ptr()), 0);

        assert_eq!(CBL_COPY_FILE(core::ptr::null(), f2.as_ptr()), -1);
        assert_eq!(C_COPY(f1.as_ptr(), f2.as_ptr(), core::ptr::null()), 0);
        assert_eq!(CBL_RENAME_FILE(core::ptr::null(), f3.as_ptr()), -1);
        assert_eq!(CBL_RENAME_FILE(f2.as_ptr(), f3.as_ptr()), 0);
        assert_eq!(CBL_DELETE_FILE(core::ptr::null()), -1);
        assert_eq!(CBL_DELETE_FILE(f3.as_ptr()), 0);
        assert_eq!(C_DELETE(core::ptr::null(), core::ptr::null()), 1);
        assert_eq!(C_DELETE(f1.as_ptr(), core::ptr::null()), 0);
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `CBL_GET_CURRENT_DIR`, `CBL_CHANGE_DIR`, `CBL_CREATE_DIR`, `CBL_DELETE_DIR`,
/// `C_MAKEDIR`, `CBL_OC_NANOSLEEP`, and `C_SLEEP`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cbl_directory_and_sleep_abi() -> Result<()> {
    let _g = serial_guard();
    let orig_cwd = std::env::current_dir()?;
    let dir = make_temp_dir()?;
    let sub1 = format!("{}/sub1\0", dir.display());
    let sub2 = format!("{}/sub2\0", dir.display());

    #[expect(unsafe_code, reason = "Testing directory and sleep C-ABI subroutines.")]
    // SAFETY: All buffers and paths are valid and CWD is restored before returning.
    unsafe {
        let mut cwd_buf = [0_u8; 512];
        assert_eq!(CBL_GET_CURRENT_DIR(0, -1, cwd_buf.as_mut_ptr()), -1);
        assert_eq!(CBL_GET_CURRENT_DIR(0, 0, cwd_buf.as_mut_ptr()), -1);
        assert_eq!(CBL_GET_CURRENT_DIR(0, 1, cwd_buf.as_mut_ptr()), 1);
        assert_eq!(CBL_GET_CURRENT_DIR(0, 512, cwd_buf.as_mut_ptr()), 0);

        assert_eq!(CBL_CREATE_DIR(core::ptr::null()), -1);
        assert_eq!(CBL_CREATE_DIR(sub1.as_ptr()), 0);
        assert_eq!(CBL_CHANGE_DIR(core::ptr::null()), -1);
        assert_eq!(CBL_CHANGE_DIR(sub1.as_ptr()), 0);
        let orig_c = format!("{}\0", orig_cwd.display());
        assert_eq!(CBL_CHANGE_DIR(orig_c.as_ptr()), 0);
        assert_eq!(CBL_DELETE_DIR(core::ptr::null()), -1);
        assert_eq!(CBL_DELETE_DIR(sub1.as_ptr()), 0);

        assert_eq!(C_MAKEDIR(sub2.as_ptr()), 0);
        let flag_d = b'D';
        assert_eq!(C_DELETE(sub2.as_ptr(), &raw const flag_d), 0);

        assert_eq!(CBL_OC_NANOSLEEP(core::ptr::null()), -1);
        let ns_bin = 1_u64.to_ne_bytes();
        assert_eq!(CBL_OC_NANOSLEEP(ns_bin.as_ptr()), 0);
        assert_eq!(C_SLEEP(core::ptr::null()), -1);
        let sec_bin = 0_u32.to_ne_bytes();
        assert_eq!(C_SLEEP(sec_bin.as_ptr()), 0);
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `C_NARG`, `C_PARAMSIZE`, `C_CALLEDBY`, and `try_dispatch_builtin_c_abi` through `cob_call`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn c_dollar_call_frame_introspection_and_dispatch_abi() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let sub1 = format!("{}/sub1\0", dir.display());
    let sub2 = format!("{}/sub2\0", dir.display());

    #[expect(unsafe_code, reason = "Testing call-frame and `C$*` dispatch C-ABI.")]
    // SAFETY: All buffers, paths, and frame stacks are valid and cleaned up.
    unsafe {
        let mut cwd_buf = [0_u8; 512];
        let sec_bin = 0_u32.to_ne_bytes();
        let flag_d = b'D';
        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame {
                module_name: String::from("PARENT"),
                param_ptrs: vec![1, 2],
                param_sizes: vec![6, 4],
                ..ActiveModuleFrame::default()
            });
            st.module_stack.push(ActiveModuleFrame {
                module_name: String::from("CHILD"),
                param_ptrs: vec![1, 2],
                param_sizes: vec![6, 4],
                ..ActiveModuleFrame::default()
            });
        });
        assert_eq!(C_NARG(core::ptr::null_mut()), -1);
        let mut narg = 0_i32;
        assert_eq!(C_NARG(&raw mut narg), 0);
        assert_eq!(narg, 2);
        assert_eq!(C_PARAMSIZE(core::ptr::null()), -1);
        let bad_idx = 0_i32;
        let idx1 = 1_i32;
        assert_eq!(C_PARAMSIZE(&raw const bad_idx), -1);
        assert_eq!(C_PARAMSIZE(&raw const idx1), 6);

        assert_eq!(C_CALLEDBY(core::ptr::null_mut(), 6), -1);
        assert_eq!(C_CALLEDBY(cwd_buf.as_mut_ptr(), 0), 1);
        let mut caller_b = [0_u8; 8];
        assert_eq!(C_CALLEDBY(caller_b.as_mut_ptr(), 8), 1);
        assert_eq!(&caller_b, b"PARENT  ");
        cob_tidy();
        assert_eq!(C_CALLEDBY(cwd_buf.as_mut_ptr(), 0), 0);
        assert_eq!(C_NARG(&raw mut narg), 0);
        assert_eq!(C_CALLEDBY(caller_b.as_mut_ptr(), 8), 0);

        let mut jtxt = *b"A \0";
        let argv_j = [jtxt.as_mut_ptr().cast::<c_void>(), core::ptr::null_mut()];
        assert_eq!(cob_call(c"C$JUSTIFY".as_ptr(), 2, argv_j.as_ptr()), 0);
        let argv_u = [
            jtxt.as_mut_ptr().cast::<c_void>(),
            core::ptr::dangling_mut::<c_void>(),
        ];
        assert_eq!(cob_call(c"C$TOUPPER".as_ptr(), 2, argv_u.as_ptr()), 0);
        assert_eq!(cob_call(c"C$TOLOWER".as_ptr(), 2, argv_u.as_ptr()), 0);
        let argv_s = [sec_bin.as_ptr().cast_mut().cast::<c_void>()];
        assert_eq!(cob_call(c"C$SLEEP".as_ptr(), 1, argv_s.as_ptr()), 0);
        let argv_n = [(&raw mut narg).cast::<c_void>()];
        assert_eq!(cob_call(c"C$NARG".as_ptr(), 1, argv_n.as_ptr()), 0);
        let param_args = [(&raw const idx1).cast_mut().cast::<c_void>()];
        let _ignored = cob_call(c"C$PARAMSIZE".as_ptr(), 1, param_args.as_ptr());
        let argv_cb = [
            caller_b.as_mut_ptr().cast::<c_void>(),
            8_usize as *mut c_void,
        ];
        assert_eq!(cob_call(c"C$CALLEDBY".as_ptr(), 2, argv_cb.as_ptr()), 0);
        let argv_mk = [sub2.as_ptr().cast_mut().cast::<c_void>()];
        assert_eq!(cob_call(c"C$MAKEDIR".as_ptr(), 1, argv_mk.as_ptr()), 0);
        let argv_dl = [
            sub2.as_ptr().cast_mut().cast::<c_void>(),
            (&raw const flag_d).cast_mut().cast::<c_void>(),
        ];
        assert_eq!(cob_call(c"C$DELETE".as_ptr(), 2, argv_dl.as_ptr()), 0);
        let copy_args = [
            sub2.as_ptr().cast_mut().cast::<c_void>(),
            sub1.as_ptr().cast_mut().cast::<c_void>(),
            core::ptr::null_mut(),
        ];
        let _ignored = cob_call(c"C$COPY".as_ptr(), 3, copy_args.as_ptr());
        let mut fi_b = [0_u8; 16];
        let argv_fi = [
            sub2.as_ptr().cast_mut().cast::<c_void>(),
            fi_b.as_mut_ptr().cast::<c_void>(),
        ];
        let _ignored = cob_call(c"C$FILEINFO".as_ptr(), 2, argv_fi.as_ptr());
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `__gg__*` `libgcobol` compatibility shims and `posix_*` bindings.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn gcobol_compat_and_posix_shims_abi() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let pfile = format!("{}/p.txt\0", dir.display());
    let num_attr = make_attr(COB_TYPE_NUMERIC_DISPLAY, 4, 0, COB_FLAG_HAVE_SIGN);
    let mut a_b = *b"0020";
    let mut b_b = *b"0004";
    let mut a_f = CobField {
        size: 4,
        data: a_b.as_mut_ptr(),
        attr: &raw const num_attr,
    };
    let b_f = CobField {
        size: 4,
        data: b_b.as_mut_ptr(),
        attr: &raw const num_attr,
    };

    #[expect(unsafe_code, reason = "Testing `__gg__*` and `posix_*` C-ABI shims.")]
    // SAFETY: Stack `CobField` structs, buffers, and scratch paths are valid throughout.
    unsafe {
        let mut out_v = Vec::new();
        gg_display_to_writer(core::ptr::null(), 0, 0, &mut out_v);
        gg_display_to_writer(b"GC".as_ptr(), 2, 1, &mut out_v);
        assert_eq!(out_v, b"GC\n");
        __gg__display(b"".as_ptr(), 0, 0);

        assert_eq!(__gg__add(core::ptr::null_mut(), &raw const b_f, 0), 1);
        assert_eq!(__gg__add(&raw mut a_f, &raw const b_f, 0), 0);
        assert_eq!(__gg__subtract(&raw mut a_f, &raw const b_f, 0), 0);
        assert_eq!(__gg__multiply(&raw mut a_f, &raw const b_f, 0), 0);
        assert_eq!(__gg__divide(&raw mut a_f, &raw const b_f, 0), 0);
        assert_eq!(cob_get_int(&raw const a_f), 20);
        assert_eq!(__gg__compare(&raw const a_f, &raw const b_f), 1);
        __gg__move(&raw mut a_f, &raw const b_f);
        assert_eq!(cob_get_int(&raw const a_f), 4);

        register_in_binary_module("GG_SUB", ResolvedEntrySymbol::from_fn(sample_subprog));
        assert_eq!(__gg__call(c"GG_SUB".as_ptr(), 0, core::ptr::null()), 77);

        assert_eq!(posix_open(core::ptr::null(), COB_POSIX_O_RDONLY, 0), -1);
        assert_eq!(
            posix_open(c"/nonexistent_coblang_999".as_ptr(), COB_POSIX_O_RDONLY, 0),
            -1
        );
        let mut msg = [0_u8; 32];
        let _ignored = posix_errno(core::ptr::null_mut(), 0);
        let _ignored = posix_errno(msg.as_mut_ptr(), msg.len());

        let write_fd = posix_open(
            pfile.as_ptr().cast::<c_char>(),
            COB_POSIX_O_WRONLY | COB_POSIX_O_CREAT | COB_POSIX_O_TRUNC,
            0o644,
        );
        assert!(write_fd >= 0);
        assert_eq!(posix_write(write_fd, core::ptr::null(), 0), 0);
        assert_eq!(posix_write(-1, b"X".as_ptr(), 1), -1);
        assert_eq!(posix_write(write_fd, b"POSIX".as_ptr(), 5), 5);
        assert_eq!(posix_close(write_fd), 0);
        assert_eq!(posix_close(-1), -1);
        assert_eq!(posix_close(9999), -1);

        let reopen_fd = posix_open(
            pfile.as_ptr().cast::<c_char>(),
            COB_POSIX_O_RDWR | COB_POSIX_O_APPEND,
            0,
        );
        assert!(reopen_fd >= 0);
        let mut rbuf = [0_u8; 5];
        assert_eq!(posix_read(reopen_fd, core::ptr::null_mut(), 0), 0);
        assert_eq!(posix_read(-1, rbuf.as_mut_ptr(), 5), -1);
        assert_eq!(posix_read(reopen_fd, rbuf.as_mut_ptr(), 5), 5);
        assert_eq!(&rbuf, b"POSIX");
        assert_eq!(posix_close(reopen_fd), 0);

        let mut st_buf = CobPosixStatBuf::default();
        assert_eq!(
            posix_stat(
                core::ptr::null(),
                &raw mut st_buf,
                size_of::<CobPosixStatBuf>()
            ),
            -1
        );
        assert_eq!(
            posix_stat(pfile.as_ptr().cast::<c_char>(), &raw mut st_buf, 8),
            -1
        );
        assert_eq!(
            posix_stat(
                c"/nonexistent_coblang_999".as_ptr(),
                &raw mut st_buf,
                size_of::<CobPosixStatBuf>()
            ),
            -1
        );
        assert_eq!(
            posix_stat(
                pfile.as_ptr().cast::<c_char>(),
                &raw mut st_buf,
                size_of::<CobPosixStatBuf>()
            ),
            0
        );
        assert_eq!(st_buf.st_size, 5);
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises remaining null, mixed-type, sign, and invalid-descriptor branches across
/// `cob_types`, `cob_lifecycle_abi`, and `cob_field_decimal_abi`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn c_abi_edge_branches_types_lifecycle_and_decimal() -> Result<()> {
    let _g = serial_guard();
    let d0 = CobDecimal {
        limbs: [5, 0, 0, 0],
        sign: 0,
        scale: 0,
    };
    assert!(d0.to_fixed_decimal().is_ok());
    let mut dn = CobDecimal::default();
    if let Ok(z) = coblang_decimal::FixedDecimal::parse_str("0.00") {
        dn.set_from_fixed_decimal(&z);
    }
    if let Ok(nz) = coblang_decimal::FixedDecimal::parse_str("1.25") {
        dn.set_from_fixed_decimal(&nz);
    }

    let num_attr = make_attr(COB_TYPE_NUMERIC_DISPLAY, 3, 0, COB_FLAG_HAVE_SIGN);
    let mut n_b = *b"12 ";
    let mut a_b = *b"ABC";
    let mut n_f = CobField {
        size: 3,
        data: n_b.as_mut_ptr(),
        attr: &raw const num_attr,
    };
    let a_f = CobField {
        size: 3,
        data: a_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };

    #[expect(
        unsafe_code,
        reason = "Testing remaining edge/null branches across lifecycle and decimal C-ABI modules."
    )]
    // SAFETY: Stack structs and intentional null/invalid field views are guarded by each C-ABI entrypoint.
    unsafe {
        let mut m_base = CobModule {
            next: core::ptr::null_mut(),
            module_name: c"M1".as_ptr(),
            module_formatted_date: core::ptr::null(),
            module_source: core::ptr::null(),
            module_entry: core::ptr::null(),
            cob_procedure_params: core::ptr::null(),
            module_num_params: 0,
            ebcdic_sign: 0,
            decimal_point: b'.',
            currency_symbol: b'$',
            numeric_separator: b',',
            flag_filename_mapping: 0,
            flag_binary_truncate: 0,
            flag_pretty_display: 0,
            flag_host_sign: 0,
        };
        let mut mp: *mut CobModule = &raw mut m_base;
        cob_module_enter(&raw mut mp, core::ptr::null_mut(), 0);
        cob_module_enter(&raw mut mp, core::ptr::null_mut(), -1);
        cob_module_enter(&raw mut mp, core::ptr::null_mut(), 2);
        cob_module_leave(mp);
        cob_module_leave(mp);
        cob_module_leave(mp);

        register_in_binary_module("EDGE_SUB", ResolvedEntrySymbol::from_fn(sample_subprog));
        assert_eq!(cob_call(c"EDGE_SUB".as_ptr(), -1, core::ptr::null()), 77);
        assert_eq!(cob_call(c"EDGE_SUB".as_ptr(), 2, core::ptr::null()), 77);

        let _ignored = cob_cmp(&raw const n_f, &raw const a_f);
        cob_real_put_sign(&raw mut n_f, -1);
        n_b.copy_from_slice(b"123");
        cob_real_put_sign(&raw mut n_f, -1);
        cob_real_put_sign(&raw mut n_f, -1);
        n_b.copy_from_slice(b"123");
        cob_real_put_sign(&raw mut n_f, 1);
        assert_eq!(n_b.len(), 3);
        cob_decimal_add(&raw mut dn, core::ptr::null());
        assert_eq!(cob_decimal_cmp(&raw const dn, core::ptr::null()), 0);
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Exercises remaining null/invalid-descriptor branches across `cob_io_string_abi` and `cob_gcobol_posix_abi`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn c_abi_edge_branches_io_string_and_gcobol_posix() -> Result<()> {
    let _g = serial_guard();
    let num_attr = make_attr(COB_TYPE_NUMERIC_DISPLAY, 3, 0, COB_FLAG_HAVE_SIGN);
    let pack_attr = make_attr(COB_TYPE_NUMERIC_PACKED, 3, 0, COB_FLAG_HAVE_SIGN);
    let mut n_b = *b"12 ";
    let mut a_b = *b"ABC";
    let mut bad_bcd = [0xFF_u8, 0xFF_u8];
    let mut n_f = CobField {
        size: 3,
        data: n_b.as_mut_ptr(),
        attr: &raw const num_attr,
    };
    let a_f = CobField {
        size: 3,
        data: a_b.as_mut_ptr(),
        attr: core::ptr::null(),
    };
    let bad_pack_f = CobField {
        size: 2,
        data: bad_bcd.as_mut_ptr(),
        attr: &raw const pack_attr,
    };
    let mut invalid_f = CobField {
        size: 3,
        data: core::ptr::null_mut(),
        attr: core::ptr::null(),
    };
    let mut zero_f = CobField {
        size: 0,
        data: core::ptr::null_mut(),
        attr: core::ptr::null(),
    };

    #[expect(
        unsafe_code,
        reason = "Testing remaining edge/null branches across string and gcobol/posix C-ABI modules."
    )]
    // SAFETY: Stack structs and intentional null/invalid field views are guarded by each C-ABI entrypoint.
    unsafe {
        let mut out_v = Vec::new();
        let mut err_v = Vec::new();
        let disp_list = [&raw const bad_pack_f];
        cob_display_to_writers(0, 0, &disp_list, &mut out_v, &mut err_v);
        cob_display(0, 0, -1, core::ptr::null());
        cob_display(0, 0, 2, core::ptr::null());

        cob_string_init(&raw mut invalid_f, core::ptr::null_mut());
        cob_string_finish();

        cob_unstring_init(&raw const a_f, core::ptr::null_mut(), 0);
        cob_unstring_into(
            &raw mut invalid_f,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        cob_unstring_finish();

        cob_unstring_init(&raw const a_f, core::ptr::null_mut(), 0);
        cob_unstring_into(&raw mut zero_f, &raw mut zero_f, core::ptr::null_mut());
        cob_unstring_finish();

        let mut p_b = *b"999";
        let mut p_f = CobField {
            size: 3,
            data: p_b.as_mut_ptr(),
            attr: &raw const num_attr,
        };
        let mut u_dst = *b"   ";
        let mut u_f = CobField {
            size: 3,
            data: u_dst.as_mut_ptr(),
            attr: core::ptr::null(),
        };
        cob_unstring_init(&raw const a_f, &raw mut p_f, 0);
        cob_unstring_into(&raw mut u_f, core::ptr::null_mut(), core::ptr::null_mut());
        cob_unstring_finish();

        cob_inspect_init(&raw mut invalid_f, 1);
        cob_inspect_characters(&raw mut invalid_f);
        cob_inspect_all(&raw mut u_f, core::ptr::null());
        cob_inspect_all(&raw mut u_f, &raw const invalid_f);
        cob_inspect_all(&raw mut invalid_f, &raw const a_f);
        cob_inspect_finish();

        gg_display_to_writer(core::ptr::null(), 3, 0, &mut out_v);
        assert_eq!(__gg__add(&raw mut n_f, core::ptr::null(), 0), 1);
        let _ignored = posix_errno(core::ptr::null_mut(), 8);
        assert_eq!(posix_read(0, core::ptr::null_mut(), 4), -1);
        assert_eq!(posix_write(1, core::ptr::null(), 4), -1);
        assert_eq!(
            posix_stat(
                c".".as_ptr(),
                core::ptr::null_mut(),
                size_of::<CobPosixStatBuf>()
            ),
            -1
        );
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Exercises `CBL_OPEN_FILE` / `CBL_CREATE_FILE` / `CBL_CHECK_FILE_EXIST` null and missing-path branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn c_abi_edge_branches_cbl_open_and_exist_errors() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let valid_f = format!("{}/ok.dat\0", dir.display());
    let missing_f = format!("{}/missing_999.dat\0", dir.display());
    let bad_dir_f = c"/nonexistent_coblang_dir_999/x.dat";
    fs::write(dir.join("ok.dat"), b"ABCD")?;

    #[expect(
        unsafe_code,
        reason = "Testing `CBL_OPEN/CREATE/CHECK` error branches."
    )]
    // SAFETY: Stack buffers and scratch paths remain valid throughout.
    unsafe {
        let src = [1_u8, 2_u8];
        assert_eq!(CBL_AND(src.as_ptr(), core::ptr::null_mut(), 2), -1);
        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame {
                param_sizes: vec![valid_f.len()],
                ..ActiveModuleFrame::default()
            });
        });
        assert_eq!(
            CBL_CHECK_FILE_EXIST(valid_f.as_ptr(), core::ptr::null_mut()),
            0
        );
        assert_eq!(
            CBL_CHECK_FILE_EXIST(missing_f.as_ptr(), core::ptr::null_mut()),
            35
        );
        cob_tidy();

        let access_read_only = 1_u8;
        let mut handle = [0_u8; 4];
        assert_eq!(
            CBL_OPEN_FILE(
                valid_f.as_ptr(),
                &raw const access_read_only,
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        assert_eq!(
            CBL_OPEN_FILE(
                core::ptr::null(),
                &raw const access_read_only,
                core::ptr::null(),
                core::ptr::null(),
                handle.as_mut_ptr()
            ),
            35
        );
        assert_eq!(
            CBL_OPEN_FILE(
                missing_f.as_ptr(),
                &raw const access_read_only,
                core::ptr::null(),
                core::ptr::null(),
                handle.as_mut_ptr()
            ),
            35
        );
        assert_eq!(
            CBL_CREATE_FILE(
                bad_dir_f.as_ptr().cast::<u8>(),
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
                handle.as_mut_ptr()
            ),
            30
        );
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `CBL_READ_FILE` and `CBL_WRITE_FILE` null-parameter and read-only/write-only handle failures.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn c_abi_edge_branches_cbl_read_write_permission_and_nulls() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let valid_f = format!("{}/ok.dat\0", dir.display());
    fs::write(dir.join("ok.dat"), b"ABCD")?;

    #[expect(unsafe_code, reason = "Testing `CBL_READ/WRITE_FILE` error branches.")]
    // SAFETY: Stack buffers and scratch paths remain valid throughout.
    unsafe {
        let access_read_only = 1_u8;
        let mut handle = [0_u8; 4];
        assert_eq!(
            CBL_OPEN_FILE(
                valid_f.as_ptr(),
                &raw const access_read_only,
                core::ptr::null(),
                core::ptr::null(),
                handle.as_mut_ptr()
            ),
            0
        );
        let off8 = 0_u64.to_ne_bytes();
        let cnt4 = 2_u32.to_ne_bytes();
        let cnt0 = 0_u32.to_ne_bytes();
        let mut rbuf = [0_u8; 4];
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                core::ptr::null(),
                rbuf.as_mut_ptr(),
                core::ptr::null(),
                rbuf.as_mut_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                off8.as_ptr(),
                core::ptr::null_mut(),
                core::ptr::null(),
                rbuf.as_mut_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                off8.as_ptr(),
                cnt4.as_ptr().cast_mut(),
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        assert_eq!(
            CBL_WRITE_FILE(
                handle.as_ptr(),
                core::ptr::null(),
                cnt4.as_ptr(),
                core::ptr::null(),
                b"XY".as_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_WRITE_FILE(
                handle.as_ptr(),
                off8.as_ptr(),
                core::ptr::null(),
                core::ptr::null(),
                b"XY".as_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_WRITE_FILE(
                handle.as_ptr(),
                off8.as_ptr(),
                cnt4.as_ptr(),
                core::ptr::null(),
                b"XY".as_ptr()
            ),
            30
        );
        assert_eq!(
            CBL_WRITE_FILE(
                handle.as_ptr(),
                off8.as_ptr(),
                cnt0.as_ptr(),
                core::ptr::null(),
                core::ptr::null()
            ),
            30
        );
        assert_eq!(CBL_CLOSE_FILE(handle.as_ptr()), 0);
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `COMP-5` parameter widths `1..=3` and unknown handle (`999`) branches on `CBL_*_FILE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn c_abi_edge_branches_cbl_widths_and_ghost_handles() -> Result<()> {
    let _g = serial_guard();
    let dir = make_temp_dir()?;
    let valid_f = format!("{}/ok.dat\0", dir.display());
    fs::write(dir.join("ok.dat"), b"ABCD")?;

    #[expect(unsafe_code, reason = "Testing `CBL_*_FILE` widths and ghost handles.")]
    // SAFETY: Stack buffers and scratch paths remain valid throughout.
    unsafe {
        let access_read_only = 1_u8;
        let mut handle = [0_u8; 4];
        assert_eq!(
            CBL_OPEN_FILE(
                valid_f.as_ptr(),
                &raw const access_read_only,
                core::ptr::null(),
                core::ptr::null(),
                handle.as_mut_ptr()
            ),
            0
        );
        let off8 = 0_u64.to_ne_bytes();
        let cnt4 = 2_u32.to_ne_bytes();
        let mut rbuf = [0_u8; 4];
        for (w_off, w_cnt) in [(1_usize, 1_usize), (2, 2), (3, 3)] {
            with_c_abi_state(|st| {
                st.module_stack.push(ActiveModuleFrame {
                    param_sizes: vec![4, w_off, w_cnt],
                    ..ActiveModuleFrame::default()
                });
            });
            let o_b = [0_u8; 4];
            let mut c_b = [1_u8, 0, 0, 0];
            let _ignored = CBL_READ_FILE(
                handle.as_ptr(),
                o_b.as_ptr(),
                c_b.as_mut_ptr(),
                core::ptr::null(),
                rbuf.as_mut_ptr(),
            );
            let _ignored = CBL_WRITE_FILE(
                handle.as_ptr(),
                o_b.as_ptr(),
                c_b.as_ptr(),
                core::ptr::null(),
                rbuf.as_ptr(),
            );
            cob_tidy();
        }

        let ghost = 999_u32.to_ne_bytes();
        let flag128 = 128_u8;
        let mut sz8 = [0_u8; 8];
        assert_eq!(
            CBL_READ_FILE(
                ghost.as_ptr(),
                sz8.as_mut_ptr(),
                rbuf.as_mut_ptr(),
                &raw const flag128,
                rbuf.as_mut_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_READ_FILE(
                ghost.as_ptr(),
                off8.as_ptr(),
                cnt4.as_ptr().cast_mut(),
                core::ptr::null(),
                rbuf.as_mut_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_WRITE_FILE(
                ghost.as_ptr(),
                off8.as_ptr(),
                cnt4.as_ptr(),
                core::ptr::null(),
                rbuf.as_ptr()
            ),
            -1
        );
        assert_eq!(CBL_FLUSH_FILE(ghost.as_ptr()), -1);
        cob_tidy();
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
