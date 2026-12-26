//! Shared test helper functions `helpers_ext_1` for `rt_abi_gap_closure_suite`.

use super::*;

/// Helper covering `POSIX-CLOCK-GETTIME`, `POSIX-STAT`, and `POSIX-LOCALTIME`.
#[expect(
    unsafe_code,
    reason = "Calls `try_dispatch_builtin_with_meta` with valid stack buffers."
)]
/// Helper `exercise_posix_udf_and_errno_builtins`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Errors
///
/// Returns `CoblangError` if `current_dir`, `set_current_dir` or a downstream fallible operation fails.
pub(super) fn exercise_posix_udf_and_errno_builtins(dir: &Path) -> Result<()> {
    let mut ret4 = [0_u8; 4];
    let mut timespec_buf = [0_u8; 16];
    let mut stat_buf = CobPosixStatBuf::default();
    let stat_sz = size_of::<CobPosixStatBuf>();

    // SAFETY: Stack buffers match all declared sizes in `sizes`.
    unsafe {
        // `POSIX-CLOCK-GETTIME`: valid sizes, zero pointers, and undersized buffers:
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-CLOCK-GETTIME",
            &[
                ret4.as_mut_ptr().addr(),
                0,
                timespec_buf.as_mut_ptr().addr(),
            ],
            &[4, 0, 16],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-CLOCK-GETTIME",
            &[
                ret4.as_mut_ptr().addr(),
                0,
                timespec_buf.as_mut_ptr().addr(),
            ],
            &[2, 0, 8],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-CLOCK-GETTIME",
            &[0, 0, 0],
            &[4, 0, 16],
            &[],
        );

        // `POSIX-STAT`: guard failures + `"Makefile"` fallback (in `dir` without & with `Makefile`) + normal path:
        for (a1, s1, a2, s2, a0, s0) in [
            (
                0_usize,
                4_usize,
                (&raw mut stat_buf).addr(),
                stat_sz,
                ret4.as_mut_ptr().addr(),
                4_usize,
            ),
            (
                b".".as_ptr().addr(),
                0,
                (&raw mut stat_buf).addr(),
                stat_sz,
                0,
                4,
            ),
            (
                b".".as_ptr().addr(),
                70_000,
                (&raw mut stat_buf).addr(),
                stat_sz,
                ret4.as_mut_ptr().addr(),
                2,
            ),
            (b".".as_ptr().addr(), 1, 0, stat_sz, 0, 0),
            (b".".as_ptr().addr(), 1, (&raw mut stat_buf).addr(), 8, 0, 0),
        ] {
            let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
                "POSIX-STAT",
                &[a0, a1, a2],
                &[s0, s1, s2],
                &[],
            );
        }
        let saved_cwd = std::env::current_dir()?;
        std::env::set_current_dir(dir)?;
        let mf_name = b"Makefile   \0";
        for create_mf in [false, true] {
            if create_mf {
                fs::write(dir.join("Makefile"), b"all:\n")?;
            }
            for nm in [mf_name.as_slice(), b".\0".as_slice()] {
                let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
                    "POSIX-STAT",
                    &[
                        ret4.as_mut_ptr().addr(),
                        nm.as_ptr().addr(),
                        (&raw mut stat_buf).addr(),
                    ],
                    &[4, nm.len(), stat_sz],
                    &[],
                );
            }
        }
        std::env::set_current_dir(saved_cwd)?;
    }
    exercise_posix_localtime_builtin(&mut ret4);
    exercise_posix_errno_and_extfh_builtins(&mut ret4);
    Ok(())
}

/// Helper covering `POSIX_SET_ERRNO`, `POSIX-ERRNO`, and `EXTFH` builtin dispatch.
#[expect(
    unsafe_code,
    reason = "Calls `try_dispatch_builtin_with_meta` and `posix_errno` with valid stack buffers."
)]
/// Helper `exercise_posix_errno_and_extfh_builtins`.
///
/// # Arguments
///
/// * `ret4` - Test `&mut [u8; 4]` ret4 argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_posix_errno_and_extfh_builtins(ret4: &mut [u8; 4]) {
    // SAFETY: Stack buffers match all declared sizes in `sizes`.
    unsafe {
        let err_in = 22_i32.to_ne_bytes();
        let mut msg_buf = [0_u8; 32];
        let _ignored =
            cob_builtins_abi::try_dispatch_builtin_with_meta("POSIX_SET_ERRNO", &[0], &[4], &[]);
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX_SET_ERRNO",
            &[err_in.as_ptr().addr()],
            &[2],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX_SET_ERRNO",
            &[err_in.as_ptr().addr()],
            &[4],
            &[],
        );
        assert_eq!(posix_errno(msg_buf.as_mut_ptr(), msg_buf.len()), 22);
        let err_in2 = 13_i32.to_ne_bytes();
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-ERRNO",
            &[
                ret4.as_mut_ptr().addr(),
                msg_buf.as_mut_ptr().addr(),
                err_in2.as_ptr().addr(),
            ],
            &[4, 32, 2],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-ERRNO",
            &[
                ret4.as_mut_ptr().addr(),
                msg_buf.as_mut_ptr().addr(),
                err_in2.as_ptr().addr(),
            ],
            &[4, 32, 4],
            &[],
        );
        let mut fcd = [0_u8; coblang_fileio::FCD3_BYTE_LEN];
        let op_close = [0xFA_u8, 0x80];
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "EXTFH",
            &[op_close.as_ptr().addr(), fcd.as_mut_ptr().addr()],
            &[2, fcd.len()],
            &[],
        );
    }
}

/// Helper covering `CBL_OPEN_FILE`/`CBL_CREATE_FILE`/`CBL_READ_FILE`/`CBL_WRITE_FILE`/`CBL_DELETE_FILE`
///
/// warning, ASCII/binary small-param, `BigEndian` offset/size, and `hint == 0` `NotFound` branches.
#[expect(
    unsafe_code,
    reason = "Tests `CBL_*_FILE` C-ABI symbols with valid stack buffers and active parameter metadata."
)]
/// Helper `exercise_cbl_file_warnings_and_big_endian`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_cbl_file_warnings_and_big_endian(dir: &Path) {
    let fpath = dir.join("cbl_warn.bin");
    let c_path = format!("{}\0", fpath.display());
    let missing_c = format!("{}\0", dir.join("no_such_file.bin").display());
    let mut handle = [0_u8; 4];
    let [u_0, u_1, u_2, u_9, b_1] = [0_u8, 1, 2, 9, b'1'];

    // SAFETY: Stack buffers and NUL-terminated path strings satisfy `CBL_*_FILE` preconditions.
    unsafe {
        // Without frame (`width == 0`, `hint == 0`): ASCII digit mode `'1'`, non-zero/zero lock & dev, bad mode, `NotFound`:
        assert_eq!(
            CBL_OPEN_FILE(
                missing_c.as_ptr(),
                &raw const b_1,
                &raw const u_0,
                &raw const u_0,
                handle.as_mut_ptr()
            ),
            35
        );
        assert_eq!(
            CBL_OPEN_FILE(
                missing_c.as_ptr(),
                &raw const u_9,
                &raw const u_1,
                &raw const u_1,
                handle.as_mut_ptr()
            ),
            -1
        );
        // Arm location so `emit_cbl_file_warning` also formats `<file>:<line>: `:
        let _ignored =
            coblang_rt_m13_set_stmt_loc(b"U; P; 15\twarn.cob".as_ptr(), 17, b"CALL".as_ptr(), 4);
        assert_eq!(
            CBL_CREATE_FILE(
                c_path.as_ptr(),
                &raw const u_9,
                &raw const u_2,
                &raw const u_2,
                handle.as_mut_ptr()
            ),
            -1
        );
        assert_eq!(
            CBL_CREATE_FILE(
                c_path.as_ptr(),
                &raw const u_2,
                &raw const u_0,
                &raw const u_0,
                handle.as_mut_ptr()
            ),
            0
        );
        let _ignored = CBL_CLOSE_FILE(handle.as_ptr());
        // `CBL_CREATE_FILE` & `CBL_DELETE_FILE` `NotFound` with `hint == 0`:
        let bad_dir_file = format!("{}\0", dir.join("no_dir").join("x.bin").display());
        assert_eq!(
            CBL_CREATE_FILE(
                bad_dir_file.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            30
        );
        assert_eq!(CBL_DELETE_FILE(missing_c.as_ptr()), -1);
    }
    exercise_cbl_file_big_endian_rw(&c_path, &mut handle);
    reset_m13_state();
}

/// Helper covering `CBL_OPEN_FILE`/`CBL_WRITE_FILE`/`CBL_READ_FILE` with `COB_FLAG_BINARY_SWAP` parameters.
///
/// # Arguments
///
/// * `c_path` - Test `&str` c path argument.
/// * `handle` - Test `&mut [u8; 4]` handle argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Tests `CBL_*_FILE` C-ABI symbols with valid stack buffers and active parameter metadata."
)]
pub(super) fn exercise_cbl_file_big_endian_rw(c_path: &str, handle: &mut [u8; 4]) {
    let [u_128, b_0] = [128_u8, b'0'];
    let two_zero_bytes = [0_u8, 0];
    // SAFETY: Stack buffers and NUL-terminated `c_path` satisfy `CBL_*_FILE` preconditions.
    unsafe {
        // Push `ActiveModuleFrame` with `param_attrs` (`COB_FLAG_BINARY_SWAP`) and `param_sizes`:
        let be_attr = ScalarParamAttr {
            field_type: COB_TYPE_NUMERIC_BINARY,
            digits: 9,
            scale: 0,
            flags: COB_FLAG_BINARY_SWAP,
        };
        let ne_attr = ScalarParamAttr {
            field_type: COB_TYPE_ALPHANUMERIC,
            digits: 0,
            scale: 0,
            flags: 0,
        };
        with_c_abi_state(|st| {
            st.module_stack.push(ActiveModuleFrame {
                module_name: String::from("CBL_BE"),
                param_sizes: vec![c_path.len() - 1, 2, 2, 2, 4],
                param_attrs: vec![ne_attr, be_attr, be_attr, ne_attr],
                ..ActiveModuleFrame::default()
            });
        });
        // `read_cbl_small_param` with `width = 2`: ASCII `" 3"`, binary BE `[0, 3]`, unparseable spaces `"  "`:
        assert_eq!(
            CBL_OPEN_FILE(
                c_path.as_ptr(),
                b" 3".as_ptr(),
                two_zero_bytes.as_ptr(),
                b"  ".as_ptr(),
                handle.as_mut_ptr()
            ),
            0
        );
        let _ignored = CBL_CLOSE_FILE(handle.as_ptr());
        assert_eq!(
            CBL_OPEN_FILE(
                c_path.as_ptr(),
                b"\x00\x03".as_ptr(),
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            0
        );

        // `CBL_WRITE_FILE` with `*flags == b'0'` and BE 2-byte offset / 4-byte count, then `CBL_READ_FILE` with `*flags == 128` (BE size) and `*flags == b'0'` (BE 4B & 8B):
        with_c_abi_state(|st| {
            if let Some(f) = st.module_stack.last_mut() {
                f.param_sizes = vec![4, 2, 4, 1, 4];
                f.param_attrs = vec![ne_attr, be_attr, be_attr, ne_attr, ne_attr];
            }
        });
        let off_2_be = 0_u16.to_be_bytes();
        let cnt_4_be = 4_u32.to_be_bytes();
        assert_eq!(
            CBL_WRITE_FILE(
                handle.as_ptr(),
                off_2_be.as_ptr(),
                cnt_4_be.as_ptr(),
                &raw const b_0,
                b"DATA".as_ptr()
            ),
            0
        );
        let mut fsize_be = [0_u8; 8];
        assert_eq!(
            CBL_READ_FILE(
                handle.as_ptr(),
                fsize_be.as_mut_ptr(),
                ptr::null_mut(),
                &raw const u_128,
                ptr::null_mut()
            ),
            0
        );
        assert_eq!(u64::from_be_bytes(fsize_be), 4);
    }
    exercise_cbl_file_big_endian_reads_and_close(handle);
}

/// Helper covering `dispatch_extended_builtin_with_meta` `CBL_*_FILE`/`_DIR` arms and `exit_proc_with_sizes` `active_exit_proc`.
#[expect(
    unsafe_code,
    reason = "Dispatches `CBL_*` file/dir subroutines with stack buffers and tests `exit_proc_with_sizes`."
)]
/// Helper `exercise_builtin_file_dispatch_and_exit_proc`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Errors
///
/// Returns `CoblangError` if `current_dir` or a downstream fallible operation fails.
pub(super) fn exercise_builtin_file_dispatch_and_exit_proc(dir: &Path) -> Result<()> {
    let f1 = format!("{}\0", dir.join("d1.bin").display());
    let f2 = format!("{}\0", dir.join("d2.bin").display());
    let f3 = format!("{}\0", dir.join("d3.bin").display());
    let sub = format!("{}\0", dir.join("sub").display());
    let mut h = [0_u8; 4];
    let mut off8 = 0_u64.to_ne_bytes();
    let mut cnt4 = 2_u32.to_ne_bytes();
    let mut buf2 = *b"OK";
    let mut finfo = [0_u8; 32];
    let saved_cwd = std::env::current_dir()?;

    let [u_1, u_3] = [1_u8, 3];

    // SAFETY: All pointer/size arrays describe valid local stack buffers.
    unsafe {
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CREATE_FILE",
            &[
                f1.as_ptr().addr(),
                (&raw const u_3).addr(),
                0,
                0,
                h.as_mut_ptr().addr(),
            ],
            &[f1.len() - 1, 1, 0, 0, 4],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_WRITE_FILE",
            &[
                h.as_ptr().addr(),
                off8.as_ptr().addr(),
                cnt4.as_ptr().addr(),
                0,
                buf2.as_ptr().addr(),
            ],
            &[4, 8, 4, 0, 2],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_FLUSH_FILE",
            &[h.as_ptr().addr()],
            &[4],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_READ_FILE",
            &[
                h.as_ptr().addr(),
                off8.as_mut_ptr().addr(),
                cnt4.as_mut_ptr().addr(),
                0,
                buf2.as_mut_ptr().addr(),
            ],
            &[4, 8, 4, 0, 2],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CLOSE_FILE",
            &[h.as_ptr().addr()],
            &[4],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_OPEN_FILE",
            &[
                f1.as_ptr().addr(),
                (&raw const u_1).addr(),
                0,
                0,
                h.as_mut_ptr().addr(),
            ],
            &[f1.len() - 1, 1, 0, 0, 4],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CLOSE_FILE",
            &[h.as_ptr().addr()],
            &[4],
            &[],
        );
    }
    exercise_builtin_dir_and_exit_proc_branches(dir, &f1, &f2, &f3, &sub, &mut finfo, &saved_cwd)
}

/// Helper covering `CBL_COPY_FILE`/`CBL_RENAME_FILE`/`CBL_*_DIR` and `exit_proc_with_sizes` `active_exit_proc`.
#[expect(
    unsafe_code,
    reason = "Dispatches `CBL_*` file/dir subroutines and `exit_proc_with_sizes` with valid stack buffers."
)]
/// Helper `exercise_builtin_dir_and_exit_proc_branches`.
///
/// # Arguments
///
/// * `_dir` - Test `&Path` dir argument.
/// * `f1` - Test `&str` f1 argument.
/// * `f2` - Test `&str` f2 argument.
/// * `f3` - Test `&str` f3 argument.
/// * `sub` - Test `&str` sub argument.
/// * `finfo` - Test `&mut [u8; 32]` finfo argument.
/// * `saved_cwd` - Test `&Path` saved cwd argument.
///
/// # Errors
///
/// Returns `CoblangError` if `set_current_dir` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_builtin_dir_and_exit_proc_branches(
    _dir: &Path,
    f1: &str,
    f2: &str,
    f3: &str,
    sub: &str,
    finfo: &mut [u8; 32],
    saved_cwd: &Path,
) -> Result<()> {
    let u_2 = 2_u8;
    // SAFETY: All pointer/size arrays describe valid local stack buffers.
    unsafe {
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CHECK_FILE_EXIST",
            &[f1.as_ptr().addr(), finfo.as_mut_ptr().addr()],
            &[f1.len() - 1, 32],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_COPY_FILE",
            &[f1.as_ptr().addr(), f2.as_ptr().addr()],
            &[f1.len() - 1, f2.len() - 1],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_RENAME_FILE",
            &[f2.as_ptr().addr(), f3.as_ptr().addr()],
            &[f2.len() - 1, f3.len() - 1],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_DELETE_FILE",
            &[f3.as_ptr().addr()],
            &[f3.len() - 1],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CREATE_DIR",
            &[sub.as_ptr().addr()],
            &[sub.len() - 1],
            &[],
        );
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_CHANGE_DIR",
            &[sub.as_ptr().addr()],
            &[sub.len() - 1],
            &[],
        );
        std::env::set_current_dir(saved_cwd)?;
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "CBL_DELETE_DIR",
            &[sub.as_ptr().addr()],
            &[sub.len() - 1],
            &[],
        );

        // `exit_proc_with_sizes` `op = 2` querying `st.active_exit_proc`:
        let cb_addr = dummy_exit_cb as *const () as usize;
        with_c_abi_state(|st| {
            st.exit_procs.clear();
            st.active_exit_proc = Some((cb_addr, 77));
        });
        let mut param9 = [0_u8; 9];
        for (d, s) in param9.iter_mut().zip(cb_addr.to_ne_bytes()) {
            *d = s;
        }
        assert_eq!(
            cob_builtins_abi::exit_proc_with_sizes(
                &raw const u_2,
                1,
                false,
                param9.as_mut_ptr(),
                9
            ),
            0
        );
        assert_eq!(param9.get(8).copied(), Some(77));
        let other_addr = cb_addr.wrapping_add(16);
        for (d, s) in param9.iter_mut().zip(other_addr.to_ne_bytes()) {
            *d = s;
        }
        assert_eq!(
            cob_builtins_abi::exit_proc_with_sizes(
                &raw const u_2,
                1,
                false,
                param9.as_mut_ptr(),
                9
            ),
            -1
        );
        with_c_abi_state(|st| st.active_exit_proc = None);
    }
    Ok(())
}

/// Builds a baseline [`FileConnectorWireSpec`] for `fileio_abi` tests.
///
/// # Arguments
///
/// * `unit` - Test `u32` unit argument.
/// * `fc` - Test `u32` fc argument.
/// * `org` - Test `HirFileOrganization` org argument.
/// * `path` - Test `&str` path argument.
pub(super) fn make_file_spec(
    unit: u32,
    fc: u32,
    org: HirFileOrganization,
    path: &str,
) -> FileConnectorWireSpec {
    FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: unit,
            owner_fc: fc,
        },
        file_name: format!("GF-{unit}-{fc}"),
        organization: org,
        access_mode: HirFileAccessMode::Dynamic,
        optionality: HirFileOptionality::Required,
        assign: WireAssignKind::Literal(String::from(path)),
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 8,
        max_record_bytes: 8,
        relative_key_digits: 0,
        lock_mode: HirFileLockMode::Default,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: if org == HirFileOrganization::Indexed {
            vec![HirKeySegment {
                offset: 0,
                length: 4,
            }]
        } else {
            Vec::new()
        },
        alternate_keys: Vec::new(),
    }
}

/// Opens a test connector encoded in `spec` with `mode` and default options, writing status into `st`.
///
/// # Arguments
///
/// * `spec` - Encoded `FileConnectorWireSpec` bytes.
/// * `mode` - `coblang_rt_file_open` mode code.
/// * `st` - Mutable 2-byte `FILE STATUS` buffer.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_open` with valid local slice pointers."
)]
pub(super) fn open_rollback_test_file(spec: &[u8], mode: i32, st: &mut [u8; 2]) {
    // SAFETY: `spec` and `st` are valid stack/heap slices for their lengths.
    unsafe {
        let _ignored = coblang_rt_file_open(
            spec.as_ptr(),
            spec.len(),
            ptr::null(),
            0,
            mode,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
    }
}

/// Writes `rec` into the open test connector encoded in `spec`, writing status into `st`.
///
/// # Arguments
///
/// * `spec` - Encoded `FileConnectorWireSpec` bytes.
/// * `rec` - Record payload bytes.
/// * `st` - Mutable 2-byte `FILE STATUS` buffer.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_write` with valid local slice pointers."
)]
pub(super) fn write_rollback_test_record(spec: &[u8], rec: &[u8], st: &mut [u8; 2]) {
    // SAFETY: `spec`, `rec`, and `st` are valid slices for their lengths.
    unsafe {
        let _ignored = coblang_rt_file_write(
            spec.as_ptr(),
            spec.len(),
            rec.as_ptr(),
            rec.len(),
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
    }
}

/// Covers `rollback_all_active_connectors` when another path is open, and when dirty files were closed prior to rollback.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_*` with valid local buffers."
)]
pub(super) fn exercise_fileio_rollback_closed_and_multi(dir: &Path) {
    let p1 = dir.join("rb1.dat").to_string_lossy().into_owned();
    let p2 = dir.join("rb2.dat").to_string_lossy().into_owned();
    let p3 = dir.join("rb3.dat").to_string_lossy().into_owned();
    let s1 =
        encode_file_connector_spec(&make_file_spec(90, 1, HirFileOrganization::Sequential, &p1));
    let s2 =
        encode_file_connector_spec(&make_file_spec(90, 2, HirFileOrganization::Sequential, &p2));
    let s3 =
        encode_file_connector_spec(&make_file_spec(90, 3, HirFileOrganization::Sequential, &p3));
    let mut st = *b"00";

    // Open both `s1` and `s2`, commit, dirty `s1` only -> `s2` hits `active_path == Some(path)` false:
    open_rollback_test_file(&s1, 1, &mut st);
    open_rollback_test_file(&s2, 1, &mut st);
    write_rollback_test_record(&s1, b"REC00001", &mut st);
    assert_eq!(CBL_OC_COMMIT(), 0);
    write_rollback_test_record(&s1, b"REC00002", &mut st);
    assert_eq!(CBL_OC_ROLLBACK(), 0);

    // SAFETY: All encoded spec slices and `st` are valid for their lengths.
    unsafe {
        let _ignored = coblang_rt_file_close(s2.as_ptr(), s2.len(), 0, st.as_mut_ptr(), 0);

        // Dirty `s1` in `Extend` (`dirty_mode != Output`) after commit, CLOSE `s1` (`open_keys.is_empty()`), then rollback:
        let _ignored = coblang_rt_file_close(s1.as_ptr(), s1.len(), 0, st.as_mut_ptr(), 0);
        open_rollback_test_file(&s1, 3, &mut st);
        write_rollback_test_record(&s1, b"REC00003", &mut st);
        let _ignored = coblang_rt_file_close(s1.as_ptr(), s1.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(CBL_OC_ROLLBACK(), 0);
        let _ignored = coblang_rt_file_close(s1.as_ptr(), s1.len(), 0, st.as_mut_ptr(), 0);
    }
    exercise_fileio_rollback_pipe_and_uncommitted(&s1, &s3, &mut st);
}

/// Covers `CBL_OC_ROLLBACK` with an active pipe connector and an uncommitted closed output file.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_*` with valid local buffers."
)]
/// Helper `exercise_fileio_rollback_pipe_and_uncommitted`.
///
/// # Arguments
///
/// * `s1` - Test `&[u8]` s1 argument.
/// * `s3` - Test `&[u8]` s3 argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_fileio_rollback_pipe_and_uncommitted(
    s1: &[u8],
    s3: &[u8],
    st: &mut [u8; 2],
) {
    // SAFETY: All encoded spec and record slices are valid for their lengths.
    unsafe {
        // Dirty `s1` via `OPEN OUTPUT` (`dirty_mode == Output`) on committed checkpoint, CLOSE `s1`, then rollback:
        assert_eq!(CBL_OC_COMMIT(), 0);
        let _ignored = coblang_rt_file_open(
            s1.as_ptr(),
            s1.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(s1.as_ptr(), s1.len(), 0, st.as_mut_ptr(), 0);
        // Also open a pipe connector so `.find(|(_, c)| c.pipe.is_none() && ...)` tests `c.pipe.is_none()` false:
        let mut pipe_sp = make_file_spec(90, 0, HirFileOrganization::LineSequential, "> true");
        pipe_sp.access_mode = HirFileAccessMode::Sequential;
        let sb_pipe = encode_file_connector_spec(&pipe_sp);
        let _ignored = coblang_rt_file_open(
            sb_pipe.as_ptr(),
            sb_pipe.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(CBL_OC_ROLLBACK(), 0);
        let _ignored = coblang_rt_file_close(s1.as_ptr(), s1.len(), 0, st.as_mut_ptr(), 0);
        let _ignored =
            coblang_rt_file_close(sb_pipe.as_ptr(), sb_pipe.len(), 0, st.as_mut_ptr(), 0);

        // Uncommitted new file (`has_restored_file == false`), closed before rollback:
        let _ignored = coblang_rt_file_open(
            s3.as_ptr(),
            s3.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            s3.as_ptr(),
            s3.len(),
            b"TEMP0001".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(s3.as_ptr(), s3.len(), 0, st.as_mut_ptr(), 0);
        assert_eq!(CBL_OC_ROLLBACK(), 0);
    }
    close_all_open_connectors();
}

/// Covers `coblang_rt_file_fh_fcd_ptr`, `coblang_rt_file_fh_keydef_ptr`, and `sync_fh_reg_before_open`.
#[expect(
    unsafe_code,
    reason = "Tests `FH--FCD` and `FH--KEYDEF` C-ABI pointers and mutates their pinned buffers."
)]
/// Helper `exercise_fileio_fcd_keydef_overrides`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_fileio_fcd_keydef_overrides(dir: &Path) {
    let mut rec = [b' '; 8];
    // SAFETY: Null/invalid and valid spec slices tested against `coblang_rt_file_fh_*_ptr`.
    unsafe {
        assert!(coblang_rt_file_fh_fcd_ptr(ptr::null(), 4, rec.as_mut_ptr()).is_null());
        assert!(coblang_rt_file_fh_fcd_ptr(b"bad".as_ptr(), 3, rec.as_mut_ptr()).is_null());
        assert!(coblang_rt_file_fh_keydef_ptr(ptr::null(), 4, rec.as_mut_ptr()).is_null());
        assert!(coblang_rt_file_fh_keydef_ptr(b"bad".as_ptr(), 3, rec.as_mut_ptr()).is_null());

        let mut line_seq_spec = make_file_spec(
            91,
            1,
            HirFileOrganization::LineSequential,
            &dir.join("ls.txt").to_string_lossy(),
        );
        line_seq_spec.access_mode = HirFileAccessMode::Sequential;
        line_seq_spec.optionality = HirFileOptionality::Optional;
        let line_seq_wire = encode_file_connector_spec(&line_seq_spec);
        assert!(
            !coblang_rt_file_fh_fcd_ptr(
                line_seq_wire.as_ptr(),
                line_seq_wire.len(),
                rec.as_mut_ptr()
            )
            .is_null()
        );

        let mut relative_spec = make_file_spec(
            91,
            2,
            HirFileOrganization::Relative,
            &dir.join("rel.dat").to_string_lossy(),
        );
        relative_spec.access_mode = HirFileAccessMode::Random;
        let relative_wire = encode_file_connector_spec(&relative_spec);
        let fcd_rel = coblang_rt_file_fh_fcd_ptr(
            relative_wire.as_ptr(),
            relative_wire.len(),
            rec.as_mut_ptr(),
        );
        assert!(!fcd_rel.is_null());
        let mut st = *b"00";
        let _ignored = coblang_rt_file_open(
            relative_wire.as_ptr(),
            relative_wire.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_open(
            relative_wire.as_ptr(),
            relative_wire.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(
            relative_wire.as_ptr(),
            relative_wire.len(),
            0,
            st.as_mut_ptr(),
            0,
        );
    }
    exercise_fileio_fcd_keydef_indexed_mutations(dir, &mut rec);
}

/// Covers `FH--KEYDEF` / `FH--FCD` indexed alternate-key sync and corrupted KDB/FCD error recovery.
#[expect(
    unsafe_code,
    reason = "Tests `FH--FCD` and `FH--KEYDEF` C-ABI pointers on an indexed file connector."
)]
/// Helper `exercise_fileio_fcd_keydef_indexed_mutations`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `rec` - Test `&mut [u8; 8]` rec argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_fileio_fcd_keydef_indexed_mutations(dir: &Path, rec: &mut [u8; 8]) {
    let mut st = *b"00";
    let isam_path = dir.join("fcd_idx.ism").to_string_lossy().into_owned();
    let mut isam_spec = make_file_spec(91, 3, HirFileOrganization::Indexed, &isam_path);
    isam_spec.alternate_keys = vec![
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 4,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: Some(HirAltKeySuppression::WhenAllByte(b' ')),
        },
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 6,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::WithDuplicates,
            suppression: Some(HirAltKeySuppression::WhenExactBytes(vec![b'0'])),
        },
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 2,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: None,
        },
    ];
    let isam_wire = encode_file_connector_spec(&isam_spec);
    // SAFETY: `isam_wire`, `rec`, and `st` are valid buffers; `kdb_ptr`/`fcd_ptr` point to runtime-owned pinned blocks.
    unsafe {
        let kdb_ptr =
            coblang_rt_file_fh_keydef_ptr(isam_wire.as_ptr(), isam_wire.len(), rec.as_mut_ptr());
        let fcd_ptr =
            coblang_rt_file_fh_fcd_ptr(isam_wire.as_ptr(), isam_wire.len(), rec.as_mut_ptr());
        assert!(!kdb_ptr.is_null() && !fcd_ptr.is_null());
        for patch in [0_u8, 1, 2, 3] {
            let kdb_slice = core::slice::from_raw_parts_mut(kdb_ptr, 92);
            let fcd_slice = core::slice::from_raw_parts_mut(fcd_ptr, coblang_fileio::FCD3_BYTE_LEN);
            match patch {
                0 => {}
                1 => {
                    if let Some(off_slot) = kdb_slice.get_mut(32..36) {
                        off_slot.copy_from_slice(&999_u32.to_be_bytes());
                    }
                }
                2 => {
                    if let Some(nl) = fcd_slice.get_mut(54..56) {
                        nl.copy_from_slice(&0_u16.to_be_bytes());
                    }
                    if let Some(nk) = kdb_slice.get_mut(6..8) {
                        nk.copy_from_slice(&0_u16.to_be_bytes());
                    }
                }
                _ => {
                    if let Some(kl) = kdb_slice.get_mut(0..2) {
                        kl.copy_from_slice(&2_u16.to_be_bytes());
                    }
                    if let Some(fv) = fcd_slice.get_mut(4..5) {
                        fv.copy_from_slice(&[99]);
                    }
                }
            }
            let _ignored = coblang_rt_file_open(
                isam_wire.as_ptr(),
                isam_wire.len(),
                ptr::null(),
                0,
                1,
                0,
                0,
                0,
                0,
                0,
                st.as_mut_ptr(),
                0,
            );
            let _ignored =
                coblang_rt_file_close(isam_wire.as_ptr(), isam_wire.len(), 0, st.as_mut_ptr(), 0);
        }
    }
}

/// Covers `WireKeyCollationOverride::NativeAscii` and `CustomRanks` across `apply_col = true` and `false`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
pub(super) fn exercise_fileio_collation_overrides(dir: &Path) {
    let mut col_sp = make_file_spec(
        91,
        4,
        HirFileOrganization::Indexed,
        &dir.join("col.ism").to_string_lossy(),
    );
    col_sp.alternate_keys = vec![
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 4,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: None,
        },
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 6,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: None,
        },
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 2,
                length: 2,
            }],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: None,
        },
    ];
    let col_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::GnuStandard,
        dyn_storage: DynamicAssignStorageKind::None,
        dyn_var_name: None,
        primary_apply_collation: true,
        alt_apply_collation: vec![false, true, false],
        has_source_location: false,
    };
    let custom_r = [0_u8; 256];
    let col_wire = encode_file_connector_spec_with_key_col(
        &col_sp,
        &col_ext,
        &WireKeyCollationOverride::NativeAscii,
        &[
            WireKeyCollationOverride::NativeAscii,
            WireKeyCollationOverride::CustomRanks(Box::new(custom_r)),
            WireKeyCollationOverride::CustomRanks(Box::new(custom_r)),
        ],
    );
    let mut st = *b"00";
    let _ignored = test_support::file_open(
        Some(&col_wire),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = test_support::file_close(Some(&col_wire), 0, Some(&mut st), 0);
}

/// Covers `COB_SEQ_CONCAT_NAME` `OPEN I-O` write-back, missing `OPTIONAL` input, and `COB_FILE_PATH` existing `OUTPUT`.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_*` with valid local buffers."
)]
/// Helper `exercise_fileio_concat_optional_and_cob_file_path`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
///
/// # Errors
///
/// Returns `CoblangError` if `write`, `read` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_fileio_concat_optional_and_cob_file_path(dir: &Path) -> Result<()> {
    let mut st = *b"00";
    // 1. Missing `OPTIONAL` file in `OPEN INPUT` (`resolved_path.exists()` false at L3494):
    let mut opt_sp = make_file_spec(
        92,
        1,
        HirFileOrganization::Sequential,
        &dir.join("opt_abs.dat").to_string_lossy(),
    );
    opt_sp.optionality = HirFileOptionality::Optional;
    let opt_b = encode_file_connector_spec(&opt_sp);
    let _ignored =
        test_support::file_open(Some(&opt_b), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"05");
    let _ignored = test_support::file_close(Some(&opt_b), 0, Some(&mut st), 0);

    // 2. `COB_FILE_PATH` with existing file in `OPEN OUTPUT` (`cand.exists()` true at L3600):
    fs::write(dir.join("in_cfp.dat"), b"12345678")?;
    let d_str = dir.to_string_lossy().into_owned();
    #[expect(
        unsafe_code,
        reason = "Stages valid UTF-8 `COB_FILE_PATH` and `COB_SEQ_CONCAT_NAME` environment overrides."
    )]
    // SAFETY: Byte slices originate from valid Rust `&str` values.
    unsafe {
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(b"COB_FILE_PATH".as_ptr(), 13);
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(0);
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(d_str.as_ptr(), d_str.len());
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(1);
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(b"COB_SEQ_CONCAT_NAME".as_ptr(), 19);
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(0);
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(b"1".as_ptr(), 1);
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(1);
    }
    let cfp_b = encode_file_connector_spec(&make_file_spec(
        92,
        2,
        HirFileOrganization::Sequential,
        "in_cfp.dat",
    ));
    let _ignored =
        test_support::file_open(Some(&cfp_b), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"00");
    let _ignored = test_support::file_close(Some(&cfp_b), 0, Some(&mut st), 0);

    // 3. `COB_SEQ_CONCAT_NAME=1` in `OPEN I-O` (`write_back = true`) with existing + missing optional parts:
    let c1 = dir.join("cat1.dat");
    let c2 = dir.join("cat2.dat");
    let c3_missing = dir.join("cat3_missing.dat");
    fs::write(&c1, b"AAAA1111")?;
    fs::write(&c2, b"BBBB2222")?;
    let joined = format!("{}+{}+{}", c1.display(), c2.display(), c3_missing.display());
    let mut cat_sp = make_file_spec(92, 3, HirFileOrganization::Sequential, &joined);
    cat_sp.access_mode = HirFileAccessMode::Sequential;
    cat_sp.optionality = HirFileOptionality::Optional;
    let cat_b = encode_file_connector_spec(&cat_sp);
    let mut rbuf = [0_u8; 8];
    // SAFETY: `cat_b` and `rbuf` are valid local buffers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            cat_b.as_ptr(),
            cat_b.len(),
            ptr::null(),
            0,
            2,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_read(
            cat_b.as_ptr(),
            cat_b.len(),
            rbuf.as_mut_ptr(),
            8,
            0,
            0,
            ptr::null(),
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_rewrite(
            cat_b.as_ptr(),
            cat_b.len(),
            b"XXXX1111".as_ptr(),
            8,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(cat_b.as_ptr(), cat_b.len(), 0, st.as_mut_ptr(), 0);
    }
    assert_eq!(fs::read(&c1)?, b"XXXX1111");
    with_global_runtime(|rt| rt.initialize_with_env(Vec::new(), |_| None));
    Ok(())
}
