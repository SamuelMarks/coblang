//! Shared test helper functions `helpers_ext` for `track_10g_rt_abi_suite`.

use super::*;

/// Exercises remaining `CBL_GC_GETOPT` (`long_only`, prefix match, missing/next-arg, truncation) branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `CBL_GC_GETOPT` C-ABI symbol and stack option buffers."
)]
pub(super) fn additional_10g_getopt_branches() {
    let _serial = serial_lock();
    with_global_runtime(|rt| rt.initialize(Vec::new()));
    // SAFETY: Null pointers handled cleanly by `CBL_GC_GETOPT`.
    let rc_empty = unsafe {
        CBL_GC_GETOPT(
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )
    };
    assert_eq!(rc_empty, -1);

    with_global_runtime(|rt| {
        rt.initialize(vec![
            String::from("/bin/myprog"),
            String::from("-"),
            String::from("-uni"),
            String::from("--req"),
            String::from("longvalue"),
            String::from("--opt=12345"),
            String::from("-za"),
            String::from("-r"),
            String::from("shortlong"),
            String::from("-r"),
        ]);
    });
    let mut long_tbl = Vec::new();
    long_tbl.extend_from_slice(&make_longopt_record(b"uniq\0", 0, 0, *b"U   "));
    long_tbl.extend_from_slice(&make_longopt_record(b"req", 1, 0, *b"R   "));
    long_tbl.extend_from_slice(&make_longopt_record(b"opt", 2, 0, *b"O   "));
    let lo_flag = 1_i32.to_ne_bytes();
    let so_no_colon = b"ar:\0";
    let mut ov2 = [b' '; 2];
    let args = [
        so_no_colon.as_ptr() as usize,
        long_tbl.as_ptr() as usize,
        0,
        lo_flag.as_ptr() as usize,
        0,
        ov2.as_mut_ptr() as usize,
    ];
    let sizes = [3_usize, long_tbl.len(), 0, 4, 0, 2];
    let be = [0_u8; 6];
    // SAFETY: Validated stack buffers.
    unsafe {
        assert!(parse_getopt_long_table(core::ptr::null(), 0).is_empty());
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'U'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), 2);
        assert_eq!(getopt_with_meta(&args, &sizes, &be), 2);
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'?'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'a'));
        assert_eq!(getopt_with_meta(&args, &sizes, &be), 2);
        assert_eq!(getopt_with_meta(&args, &sizes, &be), i32::from(b'?'));
    }
    with_global_runtime(|rt| {
        rt.initialize(vec![
            String::from("p"),
            String::from("-a"),
            String::from("-r"),
        ]);
    });
    let so_colon = b":ar:\0";
    let args_c = [
        so_colon.as_ptr() as usize,
        long_tbl.as_ptr() as usize,
        0,
        1,
        0,
        0,
    ];
    // SAFETY: Validated stack buffers.
    unsafe {
        assert_eq!(
            getopt_with_meta(&args_c, &[4, long_tbl.len(), 0, 0, 0, 0], &be),
            i32::from(b'a')
        );
        assert_eq!(
            getopt_with_meta(&args_c, &[4, long_tbl.len(), 0, 0, 0, 0], &be),
            i32::from(b':')
        );
    }
    with_global_runtime(|rt| {
        rt.initialize(vec![String::from("p"), String::from("--req")]);
    });
    // SAFETY: Validated stack buffers.
    unsafe {
        assert_eq!(
            getopt_with_meta(&args_c, &[4, long_tbl.len(), 0, 0, 0, 0], &be),
            i32::from(b'?')
        );
    }
}

/// Encodes a `LINE SEQUENTIAL` `FileConnectorWireSpec` for Track 10G `X'91'` bridge tests.
///
/// # Arguments
///
/// * `owner_unit` - Test `u32` owner unit argument.
/// * `fc_id` - Test `u32` fc id argument.
/// * `prefix` - Test `&str` prefix argument.
/// * `assign` - Test `WireAssignKind` assign argument.
pub(super) fn make_x91_ls_spec(
    owner_unit: u32,
    fc_id: u32,
    prefix: &str,
    assign: WireAssignKind,
) -> Vec<u8> {
    encode_file_connector_spec(&FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit,
            owner_fc: fc_id,
        },
        file_name: format!("{prefix}{fc_id}"),
        organization: HirFileOrganization::LineSequential,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Required,
        assign,
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 18,
        max_record_bytes: 18,
        relative_key_digits: 0,
        lock_mode: HirFileLockMode::Automatic,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    })
}

/// Exercises `dispatch_x91_builtin` functions `48` and `49` across live `OPEN`/`WRITE` cycles.
#[expect(
    unsafe_code,
    reason = "Exercises live X91 file bridge reopen and fileio_abi calls."
)]
/// Helper `run_live_x91_write_cycles`.
///
/// # Arguments
///
/// * `lit_spec` - Test `&[u8]` lit spec argument.
/// * `combined` - Test `&[u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()]` combined argument.
/// * `rec_data` - Test `&[u8; 18]` rec data argument.
/// * `fstat` - Test `&mut [u8; 2]` fstat argument.
pub(super) fn run_live_x91_write_cycles(
    lit_spec: &[u8],
    combined: &[u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()],
    rec_data: &[u8; 18],
    fstat: &mut [u8; 2],
) {
    let f48 = 48_u8;
    let f49 = 49_u8;
    let mut rbyte = 0_u8;
    // SAFETY: Validated `lit_spec`, `combined`, `rec_data`, and `fstat` stack slices.
    unsafe {
        for round in [0_u8, 1] {
            let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
                lit_spec.as_ptr(),
                lit_spec.len(),
                core::ptr::null(),
                0,
                1,
                0,
                0,
                0,
                0,
                0,
                fstat.as_mut_ptr(),
                0,
            );
            let _ignored = dispatch_x91_builtin(
                &[
                    (&raw mut rbyte) as usize,
                    (&raw const f48) as usize,
                    combined.as_ptr() as usize,
                ],
                &[1, 1, combined.len()],
                &[],
            );
            let _ignored = coblang_rt::fileio_abi::coblang_rt_file_write(
                lit_spec.as_ptr(),
                lit_spec.len(),
                rec_data.as_ptr(),
                18,
                0,
                0,
                0,
                0,
                0,
                fstat.as_mut_ptr(),
                0,
            );
            if round == 0 {
                let _ignored = dispatch_x91_builtin(
                    &[
                        (&raw mut rbyte) as usize,
                        (&raw const f49) as usize,
                        combined.as_ptr() as usize,
                    ],
                    &[1, 1, combined.len()],
                    &[],
                );
            }
            let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
                lit_spec.as_ptr(),
                lit_spec.len(),
                0,
                fstat.as_mut_ptr(),
                0,
            );
        }
    }
}

/// Exercises `dispatch_x91_builtin` functions `46` and `49` across live `OPEN INPUT`/`READ` cycles.
#[expect(
    unsafe_code,
    reason = "Exercises live X91 file bridge reopen and fileio_abi calls."
)]
/// Helper `run_live_x91_open_write_read_cycles`.
///
/// # Arguments
///
/// * `tmp_p` - Test `&std::path::Path` tmp p argument.
/// * `lit_spec` - Test `&[u8]` lit spec argument.
/// * `combined` - Test `&[u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()]` combined argument.
/// * `rec_data` - Test `&mut [u8; 18]` rec data argument.
/// * `fstat` - Test `&mut [u8; 2]` fstat argument.
pub(super) fn run_live_x91_open_write_read_cycles(
    tmp_p: &std::path::Path,
    lit_spec: &[u8],
    combined: &[u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()],
    rec_data: &mut [u8; 18],
    fstat: &mut [u8; 2],
) {
    run_live_x91_write_cycles(lit_spec, combined, rec_data, fstat);
    let f46 = 46_u8;
    let f49 = 49_u8;
    let mut rbyte = 0_u8;
    // SAFETY: Validated `lit_spec`, `combined`, `rec_data`, and `fstat` stack slices.
    unsafe {
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            lit_spec.as_ptr(),
            lit_spec.len(),
            core::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        let _ignored = dispatch_x91_builtin(
            &[
                (&raw mut rbyte) as usize,
                (&raw const f49) as usize,
                combined.as_ptr() as usize,
            ],
            &[1, 1, combined.len()],
            &[],
        );
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            lit_spec.as_ptr(),
            lit_spec.len(),
            0,
            fstat.as_mut_ptr(),
            0,
        );
        let _ignored = fs::write(tmp_p, b"\x1F\n\x1E\n");
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            lit_spec.as_ptr(),
            lit_spec.len(),
            core::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_read(
            lit_spec.as_ptr(),
            lit_spec.len(),
            rec_data.as_mut_ptr(),
            18,
            0,
            0,
            core::ptr::null(),
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        let _ignored = dispatch_x91_builtin(
            &[
                (&raw mut rbyte) as usize,
                (&raw const f46) as usize,
                combined.as_ptr() as usize,
            ],
            &[1, 1, combined.len()],
            &[],
        );
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            lit_spec.as_ptr(),
            lit_spec.len(),
            0,
            fstat.as_mut_ptr(),
            0,
        );
    }
}

/// Exercises live `X'91'` `LINE SEQUENTIAL` connector refresh and `COB_LS_INSTAB` / `COB_LS_NULLS` helpers.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises live X91 file bridge reopen and fileio_abi calls."
)]
pub(super) fn additional_10g_live_x91_branches() {
    let _serial = serial_lock();
    let (buggy_tab, exact_tab) = encode_instab_preserving_tabs(b"A\tB     C       Z ");
    assert_ne!(buggy_tab, exact_tab);
    assert!(!has_unescaped_ls_nulls_control_byte(b"PLAIN\r\n\x01"));
    assert!(!has_unescaped_ls_nulls_control_byte(b"\x00"));

    let tmp_p = std::env::temp_dir().join("coblang_x91_live_10g.dat");
    let tmp_s = tmp_p.to_string_lossy().into_owned();
    let lit_spec = make_x91_ls_spec(99, 1, "FX", WireAssignKind::Literal(tmp_s.clone()));
    let dyn_spec = make_x91_ls_spec(99, 2, "FX", WireAssignKind::DynamicBuffer);
    let env_spec = make_x91_ls_spec(99, 3, "FX", WireAssignKind::EnvOrLiteral(tmp_s.clone()));
    let dev_spec = make_x91_ls_spec(99, 4, "FX", WireAssignKind::DisplayDevice);
    let mut fstat = *b"00";
    let mut rec_data = *b"A\tB     C         ";
    let rec_attr = CobFieldAttr::default_alphanumeric();
    let mut rec_fld = CobField {
        size: rec_data.len(),
        data: rec_data.as_mut_ptr(),
        attr: &raw const rec_attr,
    };
    let mut combined = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let cf_val = CobFile {
        select_name: core::ptr::null(),
        file_status: fstat.as_mut_ptr(),
        assign: core::ptr::null_mut(),
        record: &raw mut rec_fld,
        variable_record: core::ptr::null_mut(),
        record_min: 18,
        record_max: 18,
        fd: -1,
        organization: 1,
        access_mode: 1,
        lock_mode: 0,
        open_mode: 0,
        flag_optional: 0,
    };
    let br_lit = CobX91FileBridge {
        magic: COB_X91_FILE_BRIDGE_MAGIC,
        is_line_sequential: 1,
        spec_ptr: lit_spec.as_ptr(),
        spec_len: lit_spec.len(),
        dyn_ptr: core::ptr::null(),
        dyn_len: 0,
        status_ptr: fstat.as_mut_ptr(),
    };
    let f46 = 46_u8;
    // SAFETY: Writes `CobFile + CobX91FileBridge` into `combined` and exercises `dispatch_x91_builtin`.
    unsafe {
        core::ptr::write_unaligned(combined.as_mut_ptr().cast::<CobFile>(), cf_val);
        core::ptr::write_unaligned(
            combined
                .as_mut_ptr()
                .add(size_of::<CobFile>())
                .cast::<CobX91FileBridge>(),
            br_lit,
        );
        let mut rbyte = 0_u8;
        let non_ls = CobX91FileBridge {
            is_line_sequential: 0,
            ..br_lit
        };
        let _ignored = dispatch_x91_builtin(
            &[
                (&raw mut rbyte) as usize,
                (&raw const f46) as usize,
                (&raw const non_ls) as usize,
            ],
            &[1, 1, size_of::<CobX91FileBridge>()],
            &[],
        );
        assert_eq!(rbyte, 69);
    }
    run_live_x91_open_write_read_cycles(&tmp_p, &lit_spec, &combined, &mut rec_data, &mut fstat);
    for br in [
        CobX91FileBridge {
            spec_ptr: b"bad".as_ptr(),
            spec_len: 3,
            ..br_lit
        },
        CobX91FileBridge {
            spec_ptr: dyn_spec.as_ptr(),
            spec_len: dyn_spec.len(),
            dyn_ptr: tmp_s.as_ptr(),
            dyn_len: tmp_s.len(),
            ..br_lit
        },
        CobX91FileBridge {
            spec_ptr: env_spec.as_ptr(),
            spec_len: env_spec.len(),
            ..br_lit
        },
        CobX91FileBridge {
            spec_ptr: dev_spec.as_ptr(),
            spec_len: dev_spec.len(),
            ..br_lit
        },
    ] {
        refresh_open_x91_line_seq_file(47, &br, None);
    }
    coblang_rt::fileio_abi::close_all_open_connectors();
    arm_x91_bad_char_fstat(0, -1, 0);
    let _ignored = fs::remove_file(&tmp_p);
}

/// Exercises `parse_getopt_long_table` and `getopt_with_meta` optional-arg, flag-pointer, and malformed-table branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `parse_getopt_long_table` and `getopt_with_meta` with stack option buffers."
)]
pub(super) fn verify_remaining_10g_getopt_with_meta_branches() {
    // SAFETY: Caller holds `serial_lock` and stack buffers outlive all `getopt_with_meta` calls.
    unsafe {
        let dummy_tbl = [b' '; 10];
        assert!(parse_getopt_long_table(dummy_tbl.as_ptr(), 10).is_empty());

        let mut ov_unused = [b' '; 4];
        let mut vp = *b"    ";
        let mut long_tbl = Vec::new();
        long_tbl.extend_from_slice(&make_longopt_record(
            b"alpha",
            b'1',
            (&raw mut vp) as usize,
            *b"ALPH",
        ));
        let zero_lo = 0_i32.to_ne_bytes();
        let so = b":ak::\0";
        with_global_runtime(|rt| {
            rt.initialize(vec![
                String::from("p"),
                String::from("-kopt"),
                String::from("-:"),
                String::from("--alpha=hi"),
                String::from("-a"),
            ]);
        });
        let args = [
            so.as_ptr() as usize,
            long_tbl.as_ptr() as usize,
            0,
            zero_lo.as_ptr() as usize,
            0,
            ov_unused.as_mut_ptr() as usize,
        ];
        assert_eq!(
            getopt_with_meta(&args, &[5, long_tbl.len(), 0, 4, 0, 0], &[0; 6]),
            i32::from(b'k')
        );
        assert_eq!(
            getopt_with_meta(&args, &[5, long_tbl.len(), 0, 4, 0, 4], &[0; 6]),
            i32::from(b'?')
        );
        assert_eq!(
            getopt_with_meta(&args, &[5, long_tbl.len(), 0, 4, 0, 4], &[0; 6]),
            0
        );
        with_global_runtime(|rt| {
            rt.initialize(vec![String::from("p2"), String::from("-a")]);
        });
        let args_empty_lo = [so.as_ptr() as usize, long_tbl.as_ptr() as usize, 0, 1, 0, 0];
        assert_eq!(
            getopt_with_meta(&args_empty_lo, &[5, 0, 0, 4, 0, 0], &[0; 6]),
            i32::from(b'a')
        );

        let loc_ptr = core::ptr::with_exposed_provenance_mut::<u64>(
            c"gopt.cob:12".as_ptr().expose_provenance(),
        );
        let _ignored = coblang_rt::cob_lifecycle_abi::coblang_rt_get_call_param(
            (-4_i64).cast_unsigned(),
            loc_ptr,
        );
        with_c_abi_state(|st| st.stop_run_exit_enabled = false);
        assert_eq!(getopt_with_meta(&args, &[5, 37, 0, 4, 0, 4], &[0; 6]), -1);
        with_c_abi_state(|st| st.stop_run_exit_enabled = true);
    }
}

/// Covers remaining `SYSTEM`, `sleep_with_meta`, `hosted_with_sizes`, and `getopt_with_meta` branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises C-ABI builtins and stack option buffers."
)]
pub(super) fn remaining_10g_builtins_edge_and_getopt_branches() {
    let _serial = serial_lock();
    assert_eq!(decode_sleep_u64(&[0xA1, 0x2C], false, 4), 0);
    assert_eq!(decode_sleep_u64(&[0x1A, 0x2C], false, 4), 0);
    assert!(is_x91_target_name("\u{FFFD}"));

    let saved_path = std::env::var_os("PATH");
    // SAFETY: Serialized under `serial_lock`.
    unsafe {
        std::env::remove_var("PATH");
        let _ignored = SYSTEM(c"exit 0".as_ptr().cast::<u8>());
        if let Some(p) = saved_path {
            std::env::set_var("PATH", p);
        }

        std::env::set_var("COBLANG_FAST_SLEEP", "1");
        let one4 = 0_i32.to_ne_bytes();
        assert_eq!(sleep_with_meta(one4.as_ptr(), 4, false), 0);
        std::env::remove_var("COBLANG_FAST_SLEEP");

        assert_eq!(
            resolve_invoke_scalar_arg(&[7], &[0], &[0], &[0], &[0], 0),
            7
        );
        let max_pid = i32::MAX.to_ne_bytes();
        assert_eq!(
            try_dispatch_builtin_with_meta(
                "CBL_GC_WAITPID",
                &[max_pid.as_ptr() as usize],
                &[4],
                &[0]
            ),
            Some(-1)
        );
        assert_eq!(
            try_dispatch_builtin_with_meta(
                "CBL_GC_WAITPID",
                &[max_pid.as_ptr() as usize],
                &[0],
                &[0]
            ),
            Some(-1)
        );

        let mut slot8 = [0_u8; 8];
        with_c_abi_state(|st| {
            st.reset();
            st.set_c_host_active();
            st.c_host_argv = 0;
        });
        with_global_runtime(|rt| rt.initialize(vec![String::from("p0")]));
        assert_eq!(
            hosted_with_sizes(slot8.as_mut_ptr(), 8, false, b"argv".as_ptr(), 4),
            0
        );
        assert_eq!(
            hosted_with_sizes(slot8.as_mut_ptr(), 8, false, b"argv".as_ptr(), 4),
            0
        );
        assert_eq!(
            hosted_with_sizes(slot8.as_mut_ptr(), 8, false, b"   ".as_ptr(), 3),
            1
        );

        let mut param = [0_u8; 9];
        let fn_addr = (dummy_proc_cb as *const ()).expose_provenance();
        if let Some(h) = param.get_mut(..8) {
            h.copy_from_slice(&fn_addr.to_ne_bytes());
        }
        with_c_abi_state(|st| st.exit_procs.clear());
        assert_eq!(exit_proc_with_sizes(&0, 0, false, param.as_mut_ptr(), 0), 0);
    }
    verify_remaining_10g_getopt_with_meta_branches();
}

/// Exercises `dispatch_x91_builtin` null/magic/null-record guard branches for `X'91'`.
#[expect(
    unsafe_code,
    reason = "Exercises `dispatch_x91_builtin` null/magic/null-record guards."
)]
/// Helper `run_x91_bridge_guard_branches`.
///
/// # Arguments
///
/// * `br_empty` - Test `&CobX91FileBridge` br empty argument.
/// * `fstat` - Test `&mut [u8; 2]` fstat argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn run_x91_bridge_guard_branches(br_empty: &CobX91FileBridge, fstat: &mut [u8; 2]) {
    let f46 = 46_u8;
    let mut rbyte = 0_u8;
    let zero_combined = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    // SAFETY: Validated stack buffers.
    unsafe {
        let _ignored = dispatch_x91_builtin(
            &[(&raw mut rbyte) as usize, (&raw const f46) as usize, 0],
            &[1, 1, 0],
            &[],
        );
        assert_eq!(rbyte, 69);
        let _ignored = dispatch_x91_builtin(
            &[
                (&raw mut rbyte) as usize,
                (&raw const f46) as usize,
                zero_combined.as_ptr() as usize,
            ],
            &[1, 1, zero_combined.len()],
            &[],
        );
        assert_eq!(rbyte, 69);

        let mut null_rec_comb = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
        let mut null_data_fld = CobField {
            size: 0,
            data: core::ptr::null_mut(),
            attr: core::ptr::null(),
        };
        for rec_ptr in [core::ptr::null_mut(), &raw mut null_data_fld] {
            let cf0 = CobFile {
                select_name: core::ptr::null(),
                file_status: fstat.as_mut_ptr(),
                assign: core::ptr::null_mut(),
                record: rec_ptr,
                variable_record: core::ptr::null_mut(),
                record_min: 18,
                record_max: 18,
                fd: -1,
                organization: 1,
                access_mode: 1,
                lock_mode: 0,
                open_mode: 0,
                flag_optional: 0,
            };
            core::ptr::write_unaligned(null_rec_comb.as_mut_ptr().cast::<CobFile>(), cf0);
            core::ptr::write_unaligned(
                null_rec_comb
                    .as_mut_ptr()
                    .add(size_of::<CobFile>())
                    .cast::<CobX91FileBridge>(),
                *br_empty,
            );
            let _ignored = dispatch_x91_builtin(
                &[
                    (&raw mut rbyte) as usize,
                    (&raw const f46) as usize,
                    null_rec_comb.as_ptr() as usize,
                ],
                &[1, 1, null_rec_comb.len()],
                &[],
            );
        }
    }
}

/// Exercises `refresh_open_x91_line_seq_file` offset seek, status `71` arming, and dynamic assign reopen.
#[expect(
    unsafe_code,
    reason = "Exercises `refresh_open_x91_line_seq_file` seek and dynamic assign reopen."
)]
/// Helper `run_x91_seek_and_dyn_reopen_branches`.
///
/// # Arguments
///
/// * `tmp_p` - Test `&std::path::Path` tmp p argument.
/// * `tmp_s` - Test `&str` tmp s argument.
/// * `lit_spec` - Test `&[u8]` lit spec argument.
/// * `dyn_spec` - Test `&[u8]` dyn spec argument.
/// * `br_lit` - Test `&CobX91FileBridge` br lit argument.
/// * `br_empty` - Test `&CobX91FileBridge` br empty argument.
/// * `fstat` - Test `&mut [u8; 2]` fstat argument.
pub(super) fn run_x91_seek_and_dyn_reopen_branches(
    tmp_p: &std::path::Path,
    tmp_s: &str,
    lit_spec: &[u8],
    dyn_spec: &[u8],
    br_lit: &CobX91FileBridge,
    br_empty: &CobX91FileBridge,
    fstat: &mut [u8; 2],
) {
    let mut big = Vec::from(&b"\x1F\n\x1E\n"[..]);
    big.resize(20_000, b'A');
    big.push(b'\n');
    let _ignored = fs::write(tmp_p, &big);
    // SAFETY: Validated stack wire specs and `fstat` buffer.
    unsafe {
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            lit_spec.as_ptr(),
            lit_spec.len(),
            core::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        refresh_open_x91_line_seq_file(46, br_lit, None);
        refresh_open_x91_line_seq_file(
            46,
            &CobX91FileBridge {
                status_ptr: core::ptr::null_mut(),
                ..*br_lit
            },
            None,
        );
        let mut rbuf = [0_u8; 18];
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_read(
            lit_spec.as_ptr(),
            lit_spec.len(),
            rbuf.as_mut_ptr(),
            18,
            0,
            0,
            core::ptr::null(),
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        refresh_open_x91_line_seq_file(46, br_lit, None);
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            lit_spec.as_ptr(),
            lit_spec.len(),
            0,
            fstat.as_mut_ptr(),
            0,
        );

        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            dyn_spec.as_ptr(),
            dyn_spec.len(),
            tmp_s.as_ptr(),
            tmp_s.len(),
            0,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        refresh_open_x91_line_seq_file(
            47,
            &CobX91FileBridge {
                spec_ptr: dyn_spec.as_ptr(),
                spec_len: dyn_spec.len(),
                dyn_ptr: tmp_s.as_ptr(),
                dyn_len: tmp_s.len(),
                ..*br_empty
            },
            None,
        );
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            dyn_spec.as_ptr(),
            dyn_spec.len(),
            0,
            fstat.as_mut_ptr(),
            0,
        );
    }
}

/// Opens `spec` with `mode` and default arguments for `X'91'` line-sequential bridge tests.
///
/// # Arguments
///
/// * `spec` - Encoded `FileConnectorWireSpec` bytes.
/// * `mode` - Open mode code (`0` = input, `1` = output).
/// * `fstat` - Mutable 2-byte `FILE STATUS` buffer.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_open` with valid local slice pointers."
)]
pub(super) fn open_x91_test_file(spec: &[u8], mode: i32, fstat: &mut [u8; 2]) {
    // SAFETY: `spec` and `fstat` are valid slices for their lengths.
    unsafe {
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            spec.as_ptr(),
            spec.len(),
            core::ptr::null(),
            0,
            mode,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
    }
}

/// Closes `spec` with default options for `X'91'` line-sequential bridge tests.
///
/// # Arguments
///
/// * `spec` - Encoded `FileConnectorWireSpec` bytes.
/// * `fstat` - Mutable 2-byte `FILE STATUS` buffer.
#[expect(
    unsafe_code,
    reason = "Calls `coblang_rt_file_close` with valid local slice pointers."
)]
pub(super) fn close_x91_test_file(spec: &[u8], fstat: &mut [u8; 2]) {
    // SAFETY: `spec` and `fstat` are valid slices for their lengths.
    unsafe {
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            spec.as_ptr(),
            spec.len(),
            0,
            fstat.as_mut_ptr(),
            0,
        );
    }
}

/// Exercises `COB_LS_INSTAB` `48`/`49` tab-rewrite and mismatch branches on `lit_spec`.
///
/// # Arguments
///
/// * `tmp_p` - Test `&std::path::Path` tmp p argument.
/// * `tmp_s` - Test `&str` tmp s argument.
/// * `lit_spec` - Test `&[u8]` lit spec argument.
/// * `br_lit` - Test `&CobX91FileBridge` br lit argument.
/// * `br_empty` - Test `&CobX91FileBridge` br empty argument.
/// * `fstat` - Test `&mut [u8; 2]` fstat argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn run_x91_instab_rewrite_branches(
    tmp_p: &std::path::Path,
    tmp_s: &str,
    lit_spec: &[u8],
    br_lit: &CobX91FileBridge,
    br_empty: &CobX91FileBridge,
    fstat: &mut [u8; 2],
) {
    let tab_rec = b"A\tB     C         ";
    let (buggy_bytes, exact_bytes) = encode_instab_preserving_tabs(tab_rec);
    let _ignored = fs::write(tmp_p, b"PLAIN_NO_TAB\n");
    open_x91_test_file(lit_spec, 0, fstat);
    refresh_open_x91_line_seq_file(46, br_lit, None);
    close_x91_test_file(lit_spec, fstat);

    open_x91_test_file(lit_spec, 1, fstat);
    refresh_open_x91_line_seq_file(46, br_lit, None);
    refresh_open_x91_line_seq_file(47, br_lit, None);
    refresh_open_x91_line_seq_file(48, br_lit, None);
    refresh_open_x91_line_seq_file(48, br_lit, Some(b"NO_TAB_BYTES      "));
    refresh_open_x91_line_seq_file(48, br_lit, Some(tab_rec));
    close_x91_test_file(lit_spec, fstat);

    let _ignored = fs::write(tmp_p, &buggy_bytes);
    open_x91_test_file(lit_spec, 0, fstat);
    refresh_open_x91_line_seq_file(49, br_lit, None);
    assert_eq!(
        fs::read(tmp_p).ok().as_deref(),
        Some(exact_bytes.as_slice())
    );
    let mut bad_isam_spec =
        make_x91_ls_spec(98, 9, "FY", WireAssignKind::Literal(String::from(tmp_s)));
    if let Some(org) = bad_isam_spec.iter_mut().find(|&&mut b| b == 1) {
        *org = 2;
    }
    refresh_open_x91_line_seq_file(
        47,
        &CobX91FileBridge {
            spec_ptr: bad_isam_spec.as_ptr(),
            spec_len: bad_isam_spec.len(),
            ..*br_empty
        },
        None,
    );

    open_x91_test_file(lit_spec, 1, fstat);
    refresh_open_x91_line_seq_file(48, br_lit, Some(tab_rec));
    close_x91_test_file(lit_spec, fstat);
    let _ignored = fs::write(tmp_p, b"DIFFERENT\n");
    open_x91_test_file(lit_spec, 0, fstat);
    refresh_open_x91_line_seq_file(49, br_lit, None);
    close_x91_test_file(lit_spec, fstat);
}

/// Covers remaining `X'91'` bridge layout, `encode_instab_preserving_tabs` single-space column-8, and reopen branches.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `dispatch_x91_builtin` and `refresh_open_x91_line_seq_file` branches."
)]
pub(super) fn remaining_10g_x91_reopen_and_instab_branches() {
    let _serial = serial_lock();
    let (sp_col8, _) = encode_instab_preserving_tabs(b"ABCDEFG X");
    assert_eq!(sp_col8, b"ABCDEFG X\n");

    let dev_null = fs::File::open("/dev/null").ok();
    let other_tmp = std::env::temp_dir().join("coblang_x91_other_10g.dat");
    let _ignored = fs::write(&other_tmp, b"x\n");
    let other_open = fs::File::open(&other_tmp).ok();

    let tmp_p = std::env::temp_dir().join("coblang_x91_rem_10g.dat");
    let tmp_s = tmp_p.to_string_lossy().into_owned();
    let lit_spec = make_x91_ls_spec(98, 1, "FY", WireAssignKind::Literal(tmp_s.clone()));
    let dyn_spec = make_x91_ls_spec(98, 2, "FY", WireAssignKind::DynamicBuffer);
    let mut fstat = *b"00";
    let br_empty = CobX91FileBridge {
        magic: COB_X91_FILE_BRIDGE_MAGIC,
        is_line_sequential: 1,
        spec_ptr: core::ptr::null(),
        spec_len: 0,
        dyn_ptr: core::ptr::null(),
        dyn_len: 0,
        status_ptr: fstat.as_mut_ptr(),
    };
    run_x91_bridge_guard_branches(&br_empty, &mut fstat);

    let br_lit = CobX91FileBridge {
        spec_ptr: lit_spec.as_ptr(),
        spec_len: lit_spec.len(),
        ..br_empty
    };
    refresh_open_x91_line_seq_file(
        47,
        &CobX91FileBridge {
            spec_ptr: lit_spec.as_ptr(),
            spec_len: 0,
            ..br_empty
        },
        None,
    );
    refresh_open_x91_line_seq_file(
        47,
        &CobX91FileBridge {
            dyn_ptr: tmp_s.as_ptr(),
            dyn_len: 0,
            ..br_lit
        },
        None,
    );
    let env_k = "COB_X91_ENV_TMP_10G";
    let env_spec2 = make_x91_ls_spec(
        98,
        4,
        "FY",
        WireAssignKind::ExternalEnv(String::from(env_k)),
    );
    let env_miss_spec = make_x91_ls_spec(
        98,
        5,
        "FY",
        WireAssignKind::ExternalEnv(String::from("COB_X91_UNSET_VAR_10G")),
    );
    // SAFETY: Serialized under `serial_lock` with validated stack wire specs.
    unsafe {
        std::env::set_var(env_k, &tmp_s);
        refresh_open_x91_line_seq_file(
            47,
            &CobX91FileBridge {
                spec_ptr: env_spec2.as_ptr(),
                spec_len: env_spec2.len(),
                ..br_empty
            },
            None,
        );
        refresh_open_x91_line_seq_file(
            47,
            &CobX91FileBridge {
                spec_ptr: env_miss_spec.as_ptr(),
                spec_len: env_miss_spec.len(),
                ..br_empty
            },
            None,
        );
        std::env::remove_var(env_k);
    }
    run_x91_instab_rewrite_branches(&tmp_p, &tmp_s, &lit_spec, &br_lit, &br_empty, &mut fstat);
    run_x91_seek_and_dyn_reopen_branches(
        &tmp_p, &tmp_s, &lit_spec, &dyn_spec, &br_lit, &br_empty, &mut fstat,
    );
    run_x91_connector_table_and_armed_poll_branches(
        &tmp_p, &other_tmp, &lit_spec, &br_lit, &mut fstat,
    );
    drop(other_open);
    drop(dev_null);
    coblang_rt::fileio_abi::close_all_open_connectors();
    let _ignored = fs::remove_file(&other_tmp);
    let _ignored = fs::remove_file(&tmp_p);
    arm_x91_bad_char_fstat(0, -1, 0);
}

/// Opens `(96, 1)` `Sequential`, `(97, 1)` closed `LineSequential`, and `(97, 2)` open `LineSequential`
/// sibling connectors on `other_s` so `X'91'` connector-table scans exercise every skip arm.
///
/// # Arguments
///
/// * `other_s` - Sibling file path string.
#[expect(
    unsafe_code,
    reason = "Opens and closes sibling connectors through `coblang_rt_file_open` / `coblang_rt_file_close`."
)]
pub(super) fn open_sibling_x91_test_connectors(other_s: &str) {
    let seq_other_spec = encode_file_connector_spec(&FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: 96,
            owner_fc: 1,
        },
        file_name: String::from("FS1"),
        organization: HirFileOrganization::Sequential,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Required,
        assign: WireAssignKind::Literal(String::from(other_s)),
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 2,
        max_record_bytes: 2,
        relative_key_digits: 0,
        lock_mode: HirFileLockMode::Automatic,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    });
    let ls_closed_spec =
        make_x91_ls_spec(97, 1, "FC", WireAssignKind::Literal(String::from(other_s)));
    let ls_other_spec =
        make_x91_ls_spec(97, 2, "FO", WireAssignKind::Literal(String::from(other_s)));
    let mut st = *b"00";
    // SAFETY: Validated stack wire specs and 2-byte `st` buffer.
    unsafe {
        for sp in [&seq_other_spec, &ls_closed_spec, &ls_other_spec] {
            let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
                sp.as_ptr(),
                sp.len(),
                core::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                st.as_mut_ptr(),
                0,
            );
        }
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_close(
            ls_closed_spec.as_ptr(),
            ls_closed_spec.len(),
            0,
            st.as_mut_ptr(),
            0,
        );
    }
}

/// Exercises multi-connector `X'91'` lookup skips and armed `FILE STATUS` `"71"` polling across `READ`.
///
/// # Arguments
///
/// * `tmp_p` - Target `LINE SEQUENTIAL` file path.
/// * `other_tmp` - Sibling non-matching file path.
/// * `lit_spec` - Encoded `LINE SEQUENTIAL` wire spec for `tmp_p`.
/// * `br_lit` - Bridge descriptor referencing `lit_spec`.
/// * `fstat` - Mutable 2-byte `FILE STATUS` buffer.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_file_*` and `coblang_rt_check_based` across armed `X'91'` `46` connectors."
)]
pub(super) fn run_x91_connector_table_and_armed_poll_branches(
    tmp_p: &std::path::Path,
    other_tmp: &std::path::Path,
    lit_spec: &[u8],
    br_lit: &CobX91FileBridge,
    fstat: &mut [u8; 2],
) {
    let other_s = other_tmp.to_string_lossy().into_owned();
    let _ignored = fs::write(tmp_p, b"\x1F\n\x1E\n");
    *fstat = *b"00";
    open_sibling_x91_test_connectors(&other_s);

    // SAFETY: Validated stack wire specs, record buffer, and 2-byte `fstat` buffer.
    unsafe {
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_open(
            lit_spec.as_ptr(),
            lit_spec.len(),
            core::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        *fstat = *b"00";
        refresh_open_x91_line_seq_file(46, br_lit, None);
        open_sibling_x91_test_connectors(&other_s);

        let _ignored = coblang_rt_check_based(
            fstat.as_ptr(),
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
        );
        assert_eq!(fstat, b"00");

        let mut rbuf = [0_u8; 18];
        let _ignored = coblang_rt::fileio_abi::coblang_rt_file_read(
            lit_spec.as_ptr(),
            lit_spec.len(),
            rbuf.as_mut_ptr(),
            18,
            0,
            0,
            core::ptr::null(),
            0,
            0,
            0,
            0,
            fstat.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_check_based(
            fstat.as_ptr(),
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
            core::ptr::null(),
            0,
        );
        assert_eq!(fstat, b"71");
    }

    coblang_rt::fileio_abi::close_all_open_connectors();
    *fstat = *b"00";
    arm_x91_bad_char_fstat(fstat.as_mut_ptr() as usize, -9999, 0);
    poll_armed_x91_bad_char_fstat();
    assert_eq!(fstat, b"71");
}
