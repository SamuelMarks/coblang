//! Shared test helper functions `helpers_ext_2` for `rt_abi_gap_closure_suite`.

use super::*;

/// Covers `MicroFocus` extended `OPEN` statuses (`9/21`, `9/9`, `None`, pipe re-open), `Manual` lock `REWRITE`/`DELETE FILE`,
///
/// armed M13 I/O site, and `GcIsam` `START <` fallback.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_*` with valid local buffers."
)]
/// Helper `exercise_fileio_mf_and_gc_isam_branches`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
pub(super) fn exercise_fileio_mf_and_gc_isam_branches(dir: &Path) {
    let mf_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::MicroFocus,
        dyn_storage: DynamicAssignStorageKind::None,
        dyn_var_name: None,
        primary_apply_collation: true,
        alt_apply_collation: Vec::new(),
        has_source_location: true,
    };
    let mut st = *b"00";
    // Arm M13 location so `current_armed_io_site` hits line 986 on fatal/warning path:
    // SAFETY: Valid static byte slices.
    unsafe {
        let _ignored =
            coblang_rt_m13_set_stmt_loc(b"U; P; 44\tio.cob".as_ptr(), 15, b"OPEN".as_ptr(), 4);
    }

    // 1. `mf_open_extended_status`: directory (`9/21` with non-null & null status), bad parent (`9/9`), missing file in valid dir (`None`), empty path (`""`):
    let dir_s = dir.to_string_lossy().into_owned();
    let bad_par_s = dir
        .join("no_parent_dir")
        .join("f.dat")
        .to_string_lossy()
        .into_owned();
    let miss_s = dir.join("miss.dat").to_string_lossy().into_owned();
    for (idx, path_s) in [
        (1_u32, dir_s.as_str()),
        (2, bad_par_s.as_str()),
        (3, miss_s.as_str()),
        (4, ""),
    ] {
        let wb = encode_file_connector_spec_with_ext(
            &make_file_spec(93, idx, HirFileOrganization::Sequential, path_s),
            &mf_ext,
        );
        let _ignored =
            test_support::file_open(Some(&wb), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = test_support::file_open(Some(&wb), None, (0, 0), (0, 0, 0, 0), None, 0);
    }

    // Re-opening an already-open MicroFocus pipe connector (`conn.pipe.is_none()` false at L1181):
    let mut mf_pipe_sp = make_file_spec(93, 5, HirFileOrganization::LineSequential, "> true");
    mf_pipe_sp.access_mode = HirFileAccessMode::Sequential;
    let mf_pipe_b = encode_file_connector_spec_with_ext(&mf_pipe_sp, &mf_ext);
    let _ignored = test_support::file_open(
        Some(&mf_pipe_b),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = test_support::file_open(
        Some(&mf_pipe_b),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = test_support::file_close(Some(&mf_pipe_b), 0, Some(&mut st), 0);

    // 2. MicroFocus Indexed `REWRITE` missing key (`Manual` -> `21`, `Default` -> `23`) & dirty `DELETE FILE` (`Manual` + `MicroFocus` vs `GnuStandard`):
    for (fc, lock_m) in [
        (6_u32, HirFileLockMode::Manual),
        (7, HirFileLockMode::Default),
    ] {
        let p = dir
            .join(format!("mf_idx_{fc}.ism"))
            .to_string_lossy()
            .into_owned();
        let mut sp = make_file_spec(93, fc, HirFileOrganization::Indexed, &p);
        sp.access_mode = HirFileAccessMode::Random;
        sp.lock_mode = lock_m;
        let wb = encode_file_connector_spec_with_ext(&sp, &mf_ext);
        let _ignored =
            test_support::file_open(Some(&wb), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = test_support::file_close(Some(&wb), 0, Some(&mut st), 0);
        let _ignored =
            test_support::file_open(Some(&wb), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored =
            test_support::file_rewrite(Some(&wb), Some(b"NOPE0000"), 0, 0, Some(&mut st), 0);
        let _ignored = test_support::file_write(
            Some(&wb),
            Some(b"K001DATA"),
            (0, 0),
            (0, 0, 0),
            Some(&mut st),
            0,
        );
        let _ignored = test_support::file_close(Some(&wb), 0, Some(&mut st), 0);
        let _ignored = test_support::file_delete_physical(Some(&wb), None, 0, Some(&mut st), 0);
        // Also `Manual` + `GnuStandard` on the same dirty path (`conn.ext.dialect == MicroFocus` false at L4860):
        if lock_m == HirFileLockMode::Manual {
            let mut gnu_sp = sp;
            gnu_sp.identity = WireConnectorIdentity::UnitOwned {
                owner_unit: 93,
                owner_fc: 16,
            };
            let gnu_wb = encode_file_connector_spec(&gnu_sp);
            let _ignored =
                test_support::file_delete_physical(Some(&gnu_wb), None, 0, Some(&mut st), 0);
        }
    }
    exercise_fileio_gc_isam_start_less(dir, &mut st);
    reset_m13_state();
}

/// Covers `GcIsam` `START <` (`start_kind = 3`) fallback across collated, numeric, and empty indexed files.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
pub(super) fn exercise_fileio_gc_isam_start_less(dir: &Path, st: &mut [u8; 2]) {
    // 3. `GcIsam` `START <` (`start_kind = 3`) fallback on collated, numeric, and empty files:
    for (fc, apply_col, populate) in [(8_u32, true, true), (9, false, true), (10, true, false)] {
        let p = dir
            .join(format!("gc_idx_{fc}.ism"))
            .to_string_lossy()
            .into_owned();
        let sp = make_file_spec(93, fc, HirFileOrganization::Indexed, &p);
        let gc_ext = FileConnectorWireExt {
            dialect: FileDialectProfile::GcIsam,
            dyn_storage: DynamicAssignStorageKind::None,
            dyn_var_name: None,
            primary_apply_collation: apply_col,
            alt_apply_collation: Vec::new(),
            has_source_location: false,
        };
        let wb = encode_file_connector_spec_with_ext(&sp, &gc_ext);
        let _ignored = test_support::file_open(Some(&wb), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
        if populate {
            let _ignored = test_support::file_write(
                Some(&wb),
                Some(b"M001DATA"),
                (0, 0),
                (0, 0, 0),
                Some(st),
                0,
            );
        }
        let _ignored = test_support::file_close(Some(&wb), 0, Some(st), 0);
        let _ignored = test_support::file_open(Some(&wb), None, (0, 0), (0, 0, 0, 0), Some(st), 0);
        let _ignored = test_support::file_start(
            Some(&wb),
            Some(b"A000    "),
            (0, 0, 0),
            Some(b"A000"),
            4,
            (0, 0),
            Some(st),
        );
        let _ignored = test_support::file_start(
            Some(&wb),
            Some(b"A000    "),
            (3, 0, 0),
            Some(b"A000"),
            4,
            (0, 0),
            Some(st),
        );
        let _ignored = test_support::file_close(Some(&wb), 0, Some(st), 0);
    }
}

/// Covers `extfh_close_session` filename-fallback handle resolution and `test_support::with_stdin_bytes`.
#[expect(
    unsafe_code,
    reason = "Constructs valid `FCD3` blocks and calls `EXTFH`."
)]
/// Helper `exercise_fileio_extfh_close_mismatch_and_stdin`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
pub(super) fn exercise_fileio_extfh_close_mismatch_and_stdin(dir: &Path) {
    let p1 = dir.join("ext1.seq").to_string_lossy().into_owned();
    let p2 = dir.join("ext2.seq").to_string_lossy().into_owned();
    let rec = [b'X'; 8];

    let make_fcd = |name_bytes: &[u8]| -> [u8; coblang_fileio::FCD3_BYTE_LEN] {
        let mut f = [0_u8; coblang_fileio::FCD3_BYTE_LEN];
        let put = |buf: &mut [u8], off: usize, src: &[u8]| {
            for (d, &s) in buf.iter_mut().skip(off).zip(src.iter()) {
                *d = s;
            }
        };
        put(&mut f, 2, &216_u16.to_be_bytes());
        put(&mut f, 4, &[1, 1, 0, 128, 0]);
        put(
            &mut f,
            54,
            &u16::try_from(name_bytes.len()).unwrap_or(0).to_be_bytes(),
        );
        put(&mut f, 92, &8_u32.to_be_bytes());
        put(&mut f, 96, &8_u32.to_be_bytes());
        put(&mut f, 152, &(rec.as_ptr().addr() as u64).to_ne_bytes());
        put(
            &mut f,
            160,
            &(name_bytes.as_ptr().addr() as u64).to_ne_bytes(),
        );
        f
    };

    let mut fcd1 = make_fcd(p1.as_bytes());
    let mut fcd2 = make_fcd(p2.as_bytes());
    let op_open_out = [0xFA_u8, 0x01];
    let op_close = [0xFA_u8, 0x80];

    // SAFETY: `fcd1`, `fcd2`, `p1`, `p2`, and `rec` outlive the `EXTFH` calls.
    unsafe {
        let _ignored = EXTFH(op_open_out.as_ptr(), fcd1.as_mut_ptr());
        let _ignored = EXTFH(op_open_out.as_ptr(), fcd2.as_mut_ptr());
        let h2: [u8; 8] = core::array::from_fn(|i| fcd2.get(144 + i).copied().unwrap_or(0));

        // Overwrite `fcd1`'s `handle_addr` (`144..152`) with `h2` (still open!) so close of `p1`
        // finds `p1` by filename while `st.extfh_sessions.contains_key(&h2)` is TRUE:
        for (d, &s) in fcd1.iter_mut().skip(144).zip(h2.iter()) {
            *d = s;
        }
        let _ignored = EXTFH(op_close.as_ptr(), fcd1.as_mut_ptr());

        // Re-open `fcd1` (clearing `open_mode` at FCD3 offset `7`), overwrite `handle_addr` with bogus
        // `0xDEAD_BEEF` (not in `extfh_sessions`), so `!st.extfh_sessions.contains_key(&fcd.handle_addr)` is TRUE:
        if let Some(om) = fcd1.get_mut(7..8) {
            om.copy_from_slice(&[128]);
        }
        let _ignored = EXTFH(op_open_out.as_ptr(), fcd1.as_mut_ptr());
        for (d, &s) in fcd1
            .iter_mut()
            .skip(144)
            .zip(0xDEAD_BEEF_u64.to_ne_bytes().iter())
        {
            *d = s;
        }
        let _ignored = EXTFH(op_close.as_ptr(), fcd1.as_mut_ptr());
        let _ignored = EXTFH(op_close.as_ptr(), fcd2.as_mut_ptr());
    }

    test_support::with_stdin_bytes(b"LINE1\n", || {
        let mut kb_sp = make_file_spec(94, 1, HirFileOrganization::LineSequential, "KEYBOARD");
        kb_sp.assign = WireAssignKind::KeyboardDevice;
        kb_sp.access_mode = HirFileAccessMode::Sequential;
        let kb_b = encode_file_connector_spec(&kb_sp);
        let mut st = *b"00";
        let _ignored =
            test_support::file_open(Some(&kb_b), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = test_support::file_close(Some(&kb_b), 0, Some(&mut st), 0);
    });
}

/// Covers `CBL_OPEN_FILE`, `CBL_CREATE_FILE`, and `CBL_DELETE_FILE` `NotFound && hint > 0` vs non-`NotFound` error branches.
///
/// # Arguments
///
/// * `dir` - Scratch directory for temporary test paths.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls `CBL_*_FILE` C-ABI functions with valid stack/heap path and handle buffers."
)]
pub(super) fn exercise_final_cbl_file_hint_and_dir_errors(dir: &Path) {
    let missing_file = dir.join("missing_hint_file.bin");
    let missing_s = missing_file.to_string_lossy().into_owned();
    let missing_parent_file = dir.join("no_such_subdir").join("file.bin");
    let missing_parent_s = missing_parent_file.to_string_lossy().into_owned();
    let mut dir_cstr = dir.to_string_lossy().into_owned().into_bytes();
    dir_cstr.push(0);

    let mode_w: u8 = 2;
    let mut handle = [0_u8; 4];

    // 1. Non-`NotFound` errors (`IsADirectory` / `PermissionDenied`) with `hint == 0`:
    // SAFETY: `dir_cstr` is NUL-terminated; `mode_w` is 1 byte; `handle` is 4 writable bytes.
    unsafe {
        assert_eq!(
            CBL_OPEN_FILE(
                dir_cstr.as_ptr(),
                &raw const mode_w,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr(),
            ),
            35
        );
        assert_eq!(
            CBL_CREATE_FILE(
                dir_cstr.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr(),
            ),
            30
        );
        assert_eq!(CBL_DELETE_FILE(dir_cstr.as_ptr()), -1);
    }

    // 2. `ErrorKind::NotFound && hint > 0` with an active COBOL module frame:
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            param_sizes: vec![missing_s.len(), 1, 1, 1, 4],
            ..ActiveModuleFrame::default()
        });
    });
    // SAFETY: `missing_s` matches `param_sizes[0]`.
    unsafe {
        assert_eq!(
            CBL_OPEN_FILE(
                missing_s.as_ptr(),
                &raw const mode_w,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr(),
            ),
            0x0d39
        );
        assert_eq!(CBL_DELETE_FILE(missing_s.as_ptr()), 0x0d39);
    }
    with_c_abi_state(|st| {
        if let Some(top) = st.module_stack.last_mut() {
            top.param_sizes = vec![missing_parent_s.len(), 1, 1, 1, 4];
        }
    });
    // SAFETY: `missing_parent_s` matches `param_sizes[0]`.
    unsafe {
        assert_eq!(
            CBL_CREATE_FILE(
                missing_parent_s.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr(),
            ),
            35
        );
    }
    with_c_abi_state(|st| {
        let _ignored = st.module_stack.pop();
    });
}

/// Covers `resolve_active_any_numeric_param` cached-writeback reuse and `sync_any_numeric_writebacks` defensive `continue` guards.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_get_call_param` with `-7` control packet and pops synthetic `ActiveModuleFrame`."
)]
pub(super) fn exercise_final_any_numeric_writeback_edges() {
    let mut bin_val: i32 = 42;
    let orig_addr = (&raw mut bin_val).addr();
    let bin_attr = ScalarParamAttr {
        field_type: COB_TYPE_NUMERIC_BINARY,
        digits: 9,
        scale: 0,
        flags: 0,
    };
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            param_ptrs: vec![orig_addr],
            param_sizes: vec![4],
            param_attrs: vec![bin_attr],
            param_constants: vec![0],
            ..ActiveModuleFrame::default()
        });
    });

    // First `-7` call materializes `AnyNumericWriteback` at `buf_idx = 0`; second `-7` call hits cached `existing_buf`:
    let mut pkt = [0_u64, 0_u64];
    // SAFETY: `pkt` is a valid 2-`u64` control packet for selector `-7`.
    unsafe {
        let p1 = coblang_rt_get_call_param((-7_i64).cast_unsigned(), pkt.as_mut_ptr());
        assert!(!p1.is_null());
        pkt = [0, 0];
        let p2 = coblang_rt_get_call_param((-7_i64).cast_unsigned(), pkt.as_mut_ptr());
        assert_eq!(p1, p2);
    }

    with_c_abi_state(|st| {
        if let Some(f) = st.module_stack.last_mut() {
            f.param_ptrs = vec![orig_addr];
            f.param_sizes = vec![4];
            f.owned_by_val_bufs.push(Box::from([b'1', 0_u8, b'2']));
            f.any_numeric_writebacks = vec![
                AnyNumericWriteback {
                    param_idx: 1,
                    orig_ptr: orig_addr,
                    orig_size: 4,
                    buf_idx: 0,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: orig_addr,
                    orig_size: 4,
                    buf_idx: 999,
                },
            ];
        }
    });
    pkt = [0, 0];
    // SAFETY: `pkt` is a valid 2-`u64` control packet for selector `-7`.
    unsafe {
        let _ignored = coblang_rt_get_call_param((-7_i64).cast_unsigned(), pkt.as_mut_ptr());
    }

    with_c_abi_state(|st| {
        if let Some(f) = st.module_stack.last_mut() {
            f.any_numeric_writebacks = vec![
                AnyNumericWriteback {
                    param_idx: 99,
                    orig_ptr: orig_addr,
                    orig_size: 4,
                    buf_idx: 0,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: orig_addr,
                    orig_size: 4,
                    buf_idx: 99,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: 0,
                    orig_size: 4,
                    buf_idx: 0,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: orig_addr,
                    orig_size: 0,
                    buf_idx: 0,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: orig_addr,
                    orig_size: 4,
                    buf_idx: 1,
                },
            ];
        }
    });
    let _ignored = coblang_rt::coblang_rt_pop_call_frame(0, 0);
}

/// Covers `fileio_abi` rollback without prior file, `m13` armed I/O site,
/// `sync_fh_reg_before_open` null/corrupt KDB/bad key bounds, and binary key collations.
///
/// # Arguments
///
/// * `dir` - Scratch directory for temporary files.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls audited `coblang_rt_file_*` and `coblang_rt_m13_set_stmt_loc` C-ABI entrypoints."
)]
pub(super) fn exercise_final_fileio_edges(dir: &Path) {
    use coblang_rt::fileio_abi::coblang_rt_file_fatal_abort;

    let mut st = *b"00";

    // 1. `rollback_all_active_connectors` when closed connector recreated a file with `committed_bytes == None` (`has_restored_file == false`):
    let tx_new_p = dir.join("tx_brand_new.seq").to_string_lossy().into_owned();
    let tx_sp = make_file_spec(95, 1, HirFileOrganization::Sequential, &tx_new_p);
    let tx_wb = encode_file_connector_spec(&tx_sp);
    let _ignored =
        test_support::file_open(Some(&tx_wb), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = test_support::file_close(Some(&tx_wb), 0, Some(&mut st), 0);
    let _ignored = fs::remove_file(&tx_new_p);
    assert_eq!(CBL_OC_COMMIT(), 0);
    let _ignored =
        test_support::file_open(Some(&tx_wb), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = fs::remove_file(&tx_new_p);
    let _ignored = CBL_OC_COMMIT();
    let _ignored = test_support::file_write(
        Some(&tx_wb),
        Some(b"NEWREC01"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = test_support::file_close(Some(&tx_wb), 0, Some(&mut st), 0);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    assert!(!Path::new(&tx_new_p).exists());

    // 2. `current_armed_io_site` via `m13_abi::current_armed_source_and_line` (`Some(armed)`):
    let loc_txt = b"MAIN;PARA;42\tprog.cob";
    // SAFETY: Valid UTF-8 slices passed to `coblang_rt_m13_set_stmt_loc` and `coblang_rt_file_fatal_abort`.
    unsafe {
        let _ignored =
            coblang_rt_m13_set_stmt_loc(loc_txt.as_ptr(), loc_txt.len(), b"OPEN".as_ptr(), 4);
        let miss_sp = make_file_spec(
            95,
            2,
            HirFileOrganization::Sequential,
            &dir.join("missing_fatal.seq").to_string_lossy(),
        );
        let miss_wb = encode_file_connector_spec(&miss_sp);
        let _ignored = test_support::file_open(Some(&miss_wb), None, (0, 0), (0, 0, 0, 0), None, 0);
        assert_eq!(
            coblang_rt_file_fatal_abort(miss_wb.as_ptr(), miss_wb.len()),
            1
        );
    }
    reset_m13_state();
    set_suppress_fatal_exit_for_tests(true);

    // 3. `sync_fh_reg_before_open`: `FCD-FILENAME-ADDRESS == 0`, malformed KDB `key_count`, and out-of-bounds KDB key segment:
    exercise_final_fh_reg_corrupt_edges(dir, &mut st);

    // 4. `apply_wire_key_col_override`: `BinaryUnsignedLe`, `BinarySignedLe`, and `BinarySignedBe`:
    for (fc, ovr) in [
        (10_u32, WireKeyCollationOverride::BinaryUnsignedLe),
        (11, WireKeyCollationOverride::BinarySignedLe),
        (12, WireKeyCollationOverride::BinarySignedBe),
    ] {
        let p = dir
            .join(format!("bin_col_{fc}.ism"))
            .to_string_lossy()
            .into_owned();
        let sp = make_file_spec(95, fc, HirFileOrganization::Indexed, &p);
        let ext = FileConnectorWireExt::default();
        let wb = encode_file_connector_spec_with_key_col(&sp, &ext, &ovr, &[]);
        let _ignored =
            test_support::file_open(Some(&wb), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = test_support::file_close(Some(&wb), 0, Some(&mut st), 0);
    }
}

/// Covers `fileio_abi` `already_open_in_proc`, non-MF indexed `REWRITE` `"23"`, relative MF `OPEN` path parent,
/// and internal fallback helpers.
///
/// # Arguments
///
/// * `dir` - Scratch directory for temporary files.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_final_fileio_sharing_rewrite_and_mf_rel_edges(dir: &Path) {
    use coblang_hir::HirFileSharingMode;

    let mut st = *b"00";

    // 1. `finalize_open_attempt` with `already_open_in_proc == true`:
    let shared_p = dir.join("shared_in_proc.seq");
    let _ignored = fs::write(&shared_p, b"SHARED01");
    let shared_s = shared_p.to_string_lossy().into_owned();
    let mut sh1 = make_file_spec(95, 20, HirFileOrganization::Sequential, &shared_s);
    sh1.sharing_mode = Some(HirFileSharingMode::AllOther);
    let mut sh2 = make_file_spec(95, 21, HirFileOrganization::Sequential, &shared_s);
    sh2.sharing_mode = Some(HirFileSharingMode::AllOther);
    let wb1 = encode_file_connector_spec(&sh1);
    let wb2 = encode_file_connector_spec(&sh2);
    let _ignored =
        test_support::file_open(Some(&wb1), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored =
        test_support::file_open(Some(&wb2), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = test_support::file_close(Some(&wb2), 0, Some(&mut st), 0);
    let _ignored = test_support::file_close(Some(&wb1), 0, Some(&mut st), 0);

    // 2. Non-`MicroFocus` `Indexed` `REWRITE` returning `RecordNotFound23` (`L4727 F`):
    let gnu_ism_p = dir.join("gnu_rw23.ism").to_string_lossy().into_owned();
    let mut gnu_ism = make_file_spec(95, 22, HirFileOrganization::Indexed, &gnu_ism_p);
    gnu_ism.access_mode = HirFileAccessMode::Random;
    let gnu_wb = encode_file_connector_spec(&gnu_ism);
    let _ignored =
        test_support::file_open(Some(&gnu_wb), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = test_support::file_close(Some(&gnu_wb), 0, Some(&mut st), 0);
    let _ignored =
        test_support::file_open(Some(&gnu_wb), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored =
        test_support::file_rewrite(Some(&gnu_wb), Some(b"MISS0001"), 0, 0, Some(&mut st), 0);
    assert_eq!(&st, b"23");
    let _ignored = test_support::file_close(Some(&gnu_wb), 0, Some(&mut st), 0);

    // 3. `mf_open_extended_status` on bare relative filename (`parent == Some("")`, `!par.as_os_str().is_empty() == false`):
    let mf_rel_sp = make_file_spec(
        95,
        23,
        HirFileOrganization::Sequential,
        "nonexistent_cg_mf_rel_file_99999.seq",
    );
    let mf_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::MicroFocus,
        ..FileConnectorWireExt::default()
    };
    let mf_rel_wb = encode_file_connector_spec_with_ext(&mf_rel_sp, &mf_ext);
    let _ignored = test_support::file_open(
        Some(&mf_rel_wb),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );

    // 4. Exercise `test_support::exercise_internal_fallbacks` (including orphan `TxCheckpoint` rollback):
    test_support::exercise_internal_fallbacks("");
    close_all_open_connectors();
}

/// Covers `sync_fh_reg_before_open` when `FCD-FILENAME-ADDRESS == 0`, `parse_kdb_block` fails, or `build_indexed_adapter` fails.
///
/// # Arguments
///
/// * `dir` - Scratch directory for temporary indexed files.
/// * `st` - Two-byte `FILE STATUS` buffer.
#[expect(
    unsafe_code,
    reason = "Mutates pinned `FH--FCD` and `FH--KEYDEF` buffers before `coblang_rt_file_open`."
)]
pub(super) fn exercise_final_fh_reg_corrupt_edges(dir: &Path, st: &mut [u8; 2]) {
    let mut rec = [b' '; 8];
    // Case A: `FCD-FILENAME-ADDRESS` (`160..168`) zeroed and `KDB` `key_count` (`6..8`) set to `999`:
    let p_a = dir.join("fh_corrupt_a.ism").to_string_lossy().into_owned();
    let sp_a = make_file_spec(95, 3, HirFileOrganization::Indexed, &p_a);
    let wb_a = encode_file_connector_spec(&sp_a);
    // SAFETY: `fcd_p` (`216` bytes) and `kdb_p` (`>= 40` bytes) are runtime-owned buffers for `wb_a`.
    unsafe {
        let fcd_p = coblang_rt_file_fh_fcd_ptr(wb_a.as_ptr(), wb_a.len(), rec.as_mut_ptr());
        let kdb_p = coblang_rt_file_fh_keydef_ptr(wb_a.as_ptr(), wb_a.len(), rec.as_mut_ptr());
        let fcd_s = core::slice::from_raw_parts_mut(fcd_p, coblang_fileio::FCD3_BYTE_LEN);
        let kdb_s = core::slice::from_raw_parts_mut(kdb_p, 40);
        if let Some(fa) = fcd_s.get_mut(160..168) {
            fa.fill(0);
        }
        if let Some(nk) = kdb_s.get_mut(6..8) {
            nk.copy_from_slice(&999_u16.to_be_bytes());
        }
    }
    let _ignored = test_support::file_open(Some(&wb_a), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = test_support::file_close(Some(&wb_a), 0, Some(st), 0);

    // Case B: Valid 1-key KDB (`40` bytes) whose component (`30..40`) exceeds `max_record_bytes = 8`:
    let p_b = dir.join("fh_corrupt_b.ism").to_string_lossy().into_owned();
    let sp_b = make_file_spec(95, 4, HirFileOrganization::Indexed, &p_b);
    let wb_b = encode_file_connector_spec(&sp_b);
    // SAFETY: `kdb_p` (`40` bytes) is a runtime-owned 1-key KDB buffer for `wb_b`.
    unsafe {
        let kdb_p = coblang_rt_file_fh_keydef_ptr(wb_b.as_ptr(), wb_b.len(), rec.as_mut_ptr());
        let kdb_s = core::slice::from_raw_parts_mut(kdb_p, 40);
        if let Some(comp) = kdb_s.get_mut(30..40) {
            comp.fill(0x7F);
        }
    }
    let _ignored = test_support::file_open(Some(&wb_b), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = test_support::file_close(Some(&wb_b), 0, Some(st), 0);
}

/// Covers `m12_abi` UTF-16LE `cat_code == 4` `ALL` series (`collect_alpha_series` `BytesSlice`)
/// and `m13_abi` `handle_m13_prof_control_op` `s3 == 1 | 3` module-leave guards.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Calls audited `coblang_rt_m12_*` and `coblang_rt_m13_debug_prepare` C-ABI entrypoints."
)]
pub(super) fn exercise_final_m12_and_m13_prof_edges() {
    // 1. `m12_abi`: `cat_code == 4` inside `coblang_rt_m12_series_begin(0)` + `IntrinsicId::Max`:
    let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
    let _ignored = coblang_rt_m12_series_begin(0);
    let u16_a = [b'A', 0_u8];
    let u16_b = [b'B', 0_u8];
    let mut out_ptr: *const u8 = ptr::null();
    let mut out_len: i64 = 0;
    // SAFETY: Valid slices and output pointers passed to `m12` entrypoints.
    unsafe {
        let _ignored = coblang_rt_m12_push_bytes_arg(u16_a.as_ptr(), u16_a.len(), 4);
        let _ignored = coblang_rt_m12_push_bytes_arg(u16_b.as_ptr(), u16_b.len(), 4);
        let _ignored = coblang_rt_m12_series_end();
        assert_eq!(
            coblang_rt_m12_eval_bytes(&raw mut out_ptr, &raw mut out_len),
            0
        );
        assert_eq!(out_len, 2);
    }

    // 2. `m13_abi`: `handle_m13_prof_control_op` `0x104` (`PROF_LEAVE`) `s3 == 1 | 3` module-leave guards:
    reset_m13_state();
    let prof_tmp =
        std::env::temp_dir().join(format!("cob-gap-prof-leave-{}.csv", std::process::id()));
    let prof_tmp_s = prof_tmp.to_string_lossy().into_owned();
    init_runtime_with_env_overrides(
        &["prog"],
        &[("COB_PROF_ENABLE", "1"), ("COB_PROF_FILE", &prof_tmp_s)],
    );
    let prof_op = |op: i32, line: i32, name: &[u8], cont: &[u8], s1: i64, s2: i64, s3: i64| {
        // SAFETY: Valid slices passed to `coblang_rt_m13_debug_prepare` control-opcode dispatcher.
        unsafe {
            let _ignored = coblang_rt_m13_debug_prepare(
                ptr::null_mut(),
                0,
                line,
                name.as_ptr(),
                name.len(),
                op,
                s1,
                s2,
                s3,
                cont.as_ptr(),
                cont.len(),
            );
        }
    };

    let m1 = b"MOD1\tm1.cob";
    let m2 = b"MOD2\tm2.cob";
    // Empty stack + `s3 == 3`: returns `0` early (`top_frame_kind_and_module` is `None`):
    prof_op(0x104, 10, m1, b"\t\t", 1, 0, 3);

    // Top frame is `Call` (`s2 = 4`) in `MOD1` + `s3 == 3`: `m == mod_id && k != Call` is `false`:
    prof_op(0x103, 10, m1, b"\t\tSUB", 10, 4, 0);
    prof_op(0x104, 10, m1, b"\t\t", 1, 0, 3);
    prof_op(0x104, 10, m1, b"\t\tSUB", 10, 4, 0);

    // Top frame is `Module` (`s2 = 0`) in `MOD2` + `s3 == 3` for `MOD1`: `m == mod_id` is `false`:
    prof_op(0x103, 1, m2, b"\t\t", 1, 0, 0);
    prof_op(0x104, 10, m1, b"\t\t", 1, 0, 3);

    // Arm `prof_last_para_leave = Some(("MOD1", 50))` while `MOD2` is top frame:
    // test `m == mod_id` false (`m2`), `*ln == line_num` false (`line = 99`), and `top_frame` module mismatch:
    prof_op(0x103, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m2, b"\t\t", 1, 0, 1);

    prof_op(0x103, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 99, m1, b"\t\t", 1, 0, 1);

    prof_op(0x103, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m1, b"\tP1\t", 50, 3, 0);
    // Now `top_frame` is `MOD2` (`Module`), `prev_para` is `("MOD1", 50)`, leaving `MOD1` (`s3 = 1`):
    prof_op(0x104, 50, m1, b"\t\t", 1, 0, 1);
    prof_op(0x104, 1, m2, b"\t\t", 1, 0, 0);

    // Enter `MOD1` (`Module`), `P_OUTER` (`Paragraph`), `P1` (`Paragraph`), leave `P1` (`s3 = 0` sets `prev_para = ("MOD1", 50)`),
    // then leave `MOD1` with `s3 = 3`: passes first `if` (`top` is `P_OUTER` != `Call`), hits `s3 == 3` in second `if`,
    // `prev_para` matches `("MOD1", 50)`, AND `top` is `P_OUTER` (`k != Module`) -> returns `0` at L1587!
    prof_op(0x103, 1, m1, b"\t\t", 1, 0, 0);
    prof_op(0x103, 20, m1, b"\tP_OUTER\t", 20, 3, 0);
    prof_op(0x103, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m1, b"\tP1\t", 50, 3, 0);
    prof_op(0x104, 50, m1, b"\t\t", 1, 0, 3);
    reset_m13_state();
    init_runtime_with_env_overrides(&["prog"], &[]);
    let _ignored = fs::remove_file(&prof_tmp);
}
