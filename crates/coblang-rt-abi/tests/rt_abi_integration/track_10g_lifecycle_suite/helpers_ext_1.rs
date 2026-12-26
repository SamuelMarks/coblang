//! Shared test helper functions `helpers_ext_1` for `track_10g_lifecycle_suite`.

use super::*;

/// Covers Group 3: `cob_module_enter`/`leave`, `cob_set_location`, `cob_resolve`, `cob_call*`,
///
/// `cob_func`, `cob_alloc_base`, `run_registered_exit_procs_once`, `run_registered_error_procs`,
/// and `coblang_rt_get_call_param` (`-2`..=`-9`, `decode_active_param_as_i64`, `resolve_active_any_numeric_param`).
pub(super) fn lifecycle_module_frames_calls_and_special_selectors_coverage() {
    let _serial = serial_lock();
    with_c_abi_state(|st| {
        st.reset();
        st.stop_run_exit_enabled = false;
    });
    run_exit_and_error_proc_registry_checks();
    run_module_enter_and_c_call_surface_checks();
    run_negative_call_param_selectors_checks();
}

/// Exercises `coblang_rt_current_narg`, `m12` stack queries, `coblang_rt_cancel_by_slice`, `coblang_rt_copy_cli_arg`, and `coblang_rt_raw_copy`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `m12_abi`, `coblang_rt_cancel_by_slice`, `coblang_rt_copy_cli_arg`, and `coblang_rt_raw_copy`."
)]
pub(super) fn run_narg_m12_cancel_cli_and_raw_copy_checks() {
    with_c_abi_state(|st| {
        st.reset();
        st.stop_run_exit_enabled = false;
    });
    with_global_runtime(|rt| rt.initialize(vec![String::from("prog0"), String::from("ARG1")]));
    assert_eq!(coblang_rt_current_narg(), 1);
    with_c_abi_state(CAbiRuntimeState::set_c_host_active);
    cob_call_params.store(4, Ordering::SeqCst);
    assert_eq!(coblang_rt_current_narg(), 4);
    with_c_abi_state(CAbiRuntimeState::reset);
    with_c_abi_state(|st| st.stop_run_exit_enabled = false);
    with_global_runtime(|rt| rt.initialize(vec![String::from("prog0"), String::from("ARG1")]));

    // SAFETY: Valid UTF-8 byte slices and stack buffers.
    unsafe {
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"OUTER10G".as_ptr(),
            8,
            b"outer.cob".as_ptr(),
            9,
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"INNER10G".as_ptr(),
            8,
            b"inner.cob".as_ptr(),
            9,
        );
        assert_eq!(current_m12_module_id().as_deref(), Some("INNER10G"));
        assert_eq!(current_m12_caller_id().as_deref(), Some("OUTER10G"));
        with_global_runtime(|rt| {
            rt.exceptions_mut().raise(ExceptionRecord {
                code: ExceptionCode::EcProgramNotFound,
                statement: String::from("CALL"),
                location: String::from("INNER10G; PARA; 77"),
                file_name: String::new(),
            });
        });
        assert_eq!(current_runtime_file_line().as_deref(), Some("inner.cob:77"));

        coblang_rt_cancel_by_slice(core::ptr::null(), 0);
        coblang_rt_cancel_by_slice(c"   ".as_ptr().cast(), 4);
        coblang_rt_cancel_by_slice(b"INNER10G".as_ptr(), 8);
        coblang_rt_cancel_by_slice(b"OUTER10G".as_ptr(), 8);
        let _ignored = coblang_rt::m13_abi::coblang_rt_m13_set_turn(
            i32::from(ExceptionCode::EcProgramCancelActive.to_abi_id()),
            1,
        );
        coblang_rt_cancel_by_slice(b"INNER10G".as_ptr(), 8);
        let _ignored = coblang_rt::m13_abi::coblang_rt_m13_set_turn(
            i32::from(ExceptionCode::EcProgramCancelActive.to_abi_id()),
            0,
        );
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();

        let mut cli_buf = [0_u8; 8];
        assert_eq!(coblang_rt_copy_cli_arg(1, cli_buf.as_mut_ptr(), 8), 4);
        assert_eq!(&cli_buf, b"ARG1    ");
        assert_eq!(coblang_rt_copy_cli_arg(9, cli_buf.as_mut_ptr(), 8), -1);
        let sv = coblang_rt_push_call_frame(c"M".as_ptr(), c"S".as_ptr(), 0, core::ptr::null());
        assert_eq!(coblang_rt_copy_cli_arg(1, cli_buf.as_mut_ptr(), 8), -1);
        let _ignored = coblang_rt_pop_call_frame(sv, 0);

        let mut rdst = [0_u8; 4];
        let fill_b = b'Z';
        coblang_rt_raw_copy(core::ptr::null_mut(), &raw const fill_b, 4);
        coblang_rt_raw_copy(
            rdst.as_mut_ptr(),
            &raw const fill_b,
            (-4_isize).cast_unsigned(),
        );
        assert_eq!(&rdst, b"ZZZZ");
        coblang_rt_raw_copy(rdst.as_mut_ptr(), b"XYZW".as_ptr(), 4);
        assert_eq!(&rdst, b"XYZW");
    }
}

/// Encodes a `LINE SEQUENTIAL` `FileConnectorWireSpec` for `track_10g_lifecycle_suite`.
///
/// # Arguments
///
/// * `owner_unit` - Test `u32` owner unit argument.
/// * `name` - Test `&str` name argument.
/// * `assign` - Test `WireAssignKind` assign argument.
pub(super) fn make_lifecycle_ls_wire_spec(
    owner_unit: u32,
    name: &str,
    assign: WireAssignKind,
) -> Vec<u8> {
    encode_file_connector_spec(&FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit,
            owner_fc: 1,
        },
        file_name: String::from(name),
        organization: coblang_hir::HirFileOrganization::LineSequential,
        access_mode: coblang_hir::HirFileAccessMode::Sequential,
        optionality: coblang_hir::HirFileOptionality::Required,
        assign,
        record_format: coblang_hir::HirRecordFormat::Fixed,
        min_record_bytes: 10,
        max_record_bytes: 10,
        relative_key_digits: 0,
        lock_mode: coblang_hir::HirFileLockMode::Automatic,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: coblang_hir::HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    })
}

/// Writes an adjacent `(CobFile, CobX91FileBridge)` struct pair into `buf`.
///
/// # Arguments
///
/// * `buf` - Destination stack byte array of size `size_of::<CobFile>() + size_of::<CobX91FileBridge>()`.
/// * `cf` - [`CobFile`] header value.
/// * `br` - [`CobX91FileBridge`] trailer value.
#[expect(
    unsafe_code,
    reason = "Packs `CobFile` and `CobX91FileBridge` into an unaligned byte buffer for FFI bridge tests."
)]
pub(super) const fn write_cob_file_x91_bridge_pair(
    buf: &mut [u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()],
    cf: CobFile,
    br: CobX91FileBridge,
) {
    // SAFETY: `buf` has exact size `size_of::<CobFile>() + size_of::<CobX91FileBridge>()` and `write_unaligned` has no alignment requirement.
    unsafe {
        core::ptr::write_unaligned(buf.as_mut_ptr().cast::<CobFile>(), cf);
        core::ptr::write_unaligned(
            buf.as_mut_ptr()
                .add(size_of::<CobFile>())
                .cast::<CobX91FileBridge>(),
            br,
        );
    }
}

/// Invokes `EXIT_COB_10G` and `COMP_C_10G` with packed `BY VALUE`, C-string, and `CobFile` bridge metadata words.
///
/// # Arguments
///
/// * `bridge_dyn` - Packed `CobFile + CobX91FileBridge` buffer backed by a dynamic `ASSIGN` slice.
/// * `bridge_env` - Packed `CobFile + CobX91FileBridge` buffer backed by an environment `ASSIGN` wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Invokes `coblang_rt_call_invoke` with valid stack metadata words."
)]
pub(super) fn invoke_by_value_and_bridge_meta_calls(bridge_dyn: &[u8], bridge_env: &[u8]) {
    let by_val_copy_src = *b"123";
    let c_str_arg = c"hello_c";
    let invoke_meta = [
        (-42_i64).cast_unsigned(),
        pack_explicit_meta(
            3,
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            0,
            2,
            ExplicitMetaFlags::NONE,
            0x1F,
        ),
        7_u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            2,
            ExplicitMetaFlags::BIG_ENDIAN,
            1,
        ),
        by_val_copy_src.as_ptr() as u64,
        pack_explicit_meta(
            3,
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            1,
            2,
            ExplicitMetaFlags::BY_VAL_COPY,
            0,
        ),
        by_val_copy_src.as_ptr() as u64,
        pack_explicit_meta(
            3,
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            -1,
            2,
            ExplicitMetaFlags::BY_VAL_COPY,
            0,
        ),
        c_str_arg.as_ptr() as u64,
        (2_u64 << 56) | 7,
        c_str_arg.as_ptr() as u64,
        (1_u64 << 56) | 4,
        bridge_dyn.as_ptr() as u64,
        bridge_dyn.len() as u64,
        bridge_env.as_ptr() as u64,
        bridge_env.len() as u64,
    ];
    let mut out_rc = 0_i32;
    // SAFETY: `invoke_meta`, `bridge_dyn`, `bridge_env`, and `out_rc` live on the stack for the duration of these calls.
    unsafe {
        assert_eq!(
            coblang_rt_call_invoke(
                c"CALLER\ta.cob:15\tPARA-A".as_ptr(),
                b" EXIT_COB_10G".as_ptr(),
                13,
                2,
                8,
                invoke_meta.as_ptr(),
                &raw mut out_rc
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"CALLER\ta.cob:16\tPARA-A".as_ptr(),
                b"COMP_C_10G".as_ptr(),
                10,
                0,
                2,
                invoke_meta.as_ptr(),
                &raw mut out_rc
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"CALLER\ta.cob:17".as_ptr(),
                b"COMP_C_10G".as_ptr(),
                10,
                1,
                8,
                invoke_meta.as_ptr(),
                &raw mut out_rc
            ),
            -1
        );
    }
}

/// Exercises `coblang_rt_call_invoke` `BY VALUE` marshaling, companion C calls, and `CobFile + CobX91FileBridge` sync.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn run_call_invoke_by_value_and_bridge_sync_checks() {
    let mut dyn_assign_buf = *b"OLD_NAME        ";
    let mut assign_str = *b"new_assigned.dat\0";
    let assign_attr = CobFieldAttr::default_alphanumeric();
    let mut assign_fld = CobField {
        size: assign_str.len(),
        data: assign_str.as_mut_ptr(),
        attr: &raw const assign_attr,
    };
    let env_wire = make_lifecycle_ls_wire_spec(
        77,
        "FENV",
        WireAssignKind::EnvOrLiteral(String::from("COB_10G_BRIDGE_ENV")),
    );
    let cf_bridge_val = CobFile {
        select_name: core::ptr::null(),
        file_status: core::ptr::null_mut(),
        assign: &raw mut assign_fld,
        record: core::ptr::null_mut(),
        variable_record: core::ptr::null_mut(),
        record_min: 10,
        record_max: 10,
        fd: -1,
        organization: 1,
        access_mode: 1,
        lock_mode: 0,
        open_mode: 0,
        flag_optional: 0,
    };
    let mut bridge_dyn = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    let mut bridge_env = [0_u8; size_of::<CobFile>() + size_of::<CobX91FileBridge>()];
    write_cob_file_x91_bridge_pair(
        &mut bridge_dyn,
        cf_bridge_val,
        CobX91FileBridge {
            magic: COB_X91_FILE_BRIDGE_MAGIC,
            is_line_sequential: 1,
            spec_ptr: core::ptr::null(),
            spec_len: 0,
            dyn_ptr: dyn_assign_buf.as_mut_ptr(),
            dyn_len: dyn_assign_buf.len(),
            status_ptr: core::ptr::null_mut(),
        },
    );
    write_cob_file_x91_bridge_pair(
        &mut bridge_env,
        cf_bridge_val,
        CobX91FileBridge {
            magic: COB_X91_FILE_BRIDGE_MAGIC,
            is_line_sequential: 1,
            spec_ptr: env_wire.as_ptr(),
            spec_len: env_wire.len(),
            dyn_ptr: core::ptr::null(),
            dyn_len: 0,
            status_ptr: core::ptr::null_mut(),
        },
    );
    invoke_by_value_and_bridge_meta_calls(&bridge_dyn, &bridge_env);
    assert_eq!(&dyn_assign_buf, b"new_assigned.dat");
    assert_eq!(
        with_global_runtime(|rt| rt.lookup_env("COB_10G_BRIDGE_ENV")).as_deref(),
        Some("new_assigned.dat")
    );
}

/// Exercises `coblang_rt_call_invoke` `X'91'`, function-pointer (`target_len < 0`), and `CHAINING` rejection paths.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_call_invoke` pointer and chaining modes."
)]
pub(super) fn run_call_invoke_ptr_and_chaining_checks() {
    // SAFETY: Validated stack buffers and registered function pointers.
    unsafe {
        let mut r91 = 0_u8;
        let f99 = 99_u8;
        let x91_meta = [
            (&raw mut r91) as u64,
            1_u64,
            (&raw const f99) as u64,
            1_u64,
            0_u64,
            0_u64,
        ];
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                [0x91_u8].as_ptr(),
                1,
                0,
                3,
                x91_meta.as_ptr(),
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                core::ptr::null(),
                -1,
                1,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let reg_ptr = cob_resolve(c"EXIT_COB_10G".as_ptr()).cast::<u8>();
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                reg_ptr,
                -1,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                core::ptr::null(),
                (target_ret77 as *const ()).cast::<u8>(),
                -2,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            0
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"M\tt.cob:2".as_ptr(),
                b"CHAIN_NONEXIT_10G".as_ptr(),
                17,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
    }
}

/// Exercises `coblang_rt_call_invoke` recursive non-recursive `INITIAL`, negative-cache, and containment-violation paths.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_call_invoke` recursive initial, cache, and containment guards."
)]
pub(super) fn run_call_invoke_recursive_init_and_cache_checks() {
    // SAFETY: Validated C strings and balanced push/pop call frames.
    unsafe {
        let sv_init = coblang_rt_push_call_frame(
            c"M".as_ptr(),
            c"INIT_NONREC_10G".as_ptr(),
            0,
            core::ptr::null(),
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"INIT_NONREC_10G\ti.cob:4".as_ptr(),
                b"ALT_INIT_10G".as_ptr(),
                12,
                1,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let _ignored = coblang_rt::m13_abi::coblang_rt_m13_set_turn(
            i32::from(ExceptionCode::EcProgramRecursiveCall.to_abi_id()),
            1,
        );
        assert_eq!(
            coblang_rt_call_invoke(
                c"INIT_NONREC_10G".as_ptr(),
                b"INIT_NONREC_10G".as_ptr(),
                15,
                0,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
        let _ignored = coblang_rt::m13_abi::coblang_rt_m13_set_turn(
            i32::from(ExceptionCode::EcProgramRecursiveCall.to_abi_id()),
            0,
        );
        let _ignored = coblang_rt_pop_call_frame(sv_init, 0);

        for _ in 0..2 {
            assert_eq!(
                coblang_rt_call_invoke(
                    c"M".as_ptr(),
                    b"CACHE_MISS_10G".as_ptr(),
                    14,
                    0,
                    0,
                    core::ptr::null(),
                    core::ptr::null_mut()
                ),
                -1
            );
        }
        assert_eq!(
            coblang_rt_call_invoke(
                c"M".as_ptr(),
                b"EXIT_COB_10G".as_ptr(),
                12,
                5,
                0,
                core::ptr::null(),
                core::ptr::null_mut()
            ),
            -1
        );
    }
}

/// Covers Group 4: `coblang_rt_current_narg`, `m12` IDs, `coblang_rt_copy_cli_arg`,
/// `coblang_rt_cancel_by_slice`, `coblang_rt_call_invoke` (all modes/flags/bridges), and `coblang_rt_raw_copy`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn lifecycle_call_invoke_cancel_chaining_and_bridge_coverage() {
    let _serial = serial_lock();
    for mode in [
        "copy_cli_chaining_exit",
        "cancel_active_exit",
        "unres_invoke_exit",
        "chaining_invoke_exit",
    ] {
        assert_eq!(
            run_lifecycle_worker(mode, &["lifecycle_isolated_worker"], None),
            1
        );
    }
    run_narg_m12_cancel_cli_and_raw_copy_checks();

    register_in_binary_module(
        "EXIT_COB_10G",
        ResolvedEntrySymbol::from_thunk(target_ret77, thunk_ret77, None),
    );
    register_in_binary_module(
        "COMP_C_10G",
        ResolvedEntrySymbol::from_fn(companion_c_inspector),
    );
    register_in_binary_module(
        "INIT_NONREC_10G",
        ResolvedEntrySymbol::from_thunk(target_ret77, thunk_ret77, None)
            .with_program_flags(coblang_dynload::EntryProgramFlags::NONREC_INITIAL),
    );
    register_in_binary_module(
        "CHAIN_NONEXIT_10G",
        ResolvedEntrySymbol::from_fn(target_ret77)
            .with_program_flags(coblang_dynload::EntryProgramFlags::CHAINING),
    );
    register_entry_owner_global("ALT_INIT_10G", "INIT_NONREC_10G");
    register_containment_rule_global(
        "PRIV_CHILD_10G",
        Some("PARENT_10G"),
        ContainedVisibility::Private,
    );
    register_in_binary_module("PRIV_CHILD_10G", ResolvedEntrySymbol::from_fn(target_ret77));

    run_call_invoke_by_value_and_bridge_sync_checks();
    run_call_invoke_ptr_and_chaining_checks();
    run_call_invoke_recursive_init_and_cache_checks();
}

/// Exercises all `cob_get/put_*_param` and `cob_get/put_field_*` C-ABI parameter/field accessors.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `libcob.h` parameter and `cob_field` accessor FFI functions."
)]
pub(super) fn run_param_and_field_accessor_checks() {
    assert_eq!(cob_get_param_type(1), -1);
    assert_eq!(cob_get_param_digits(1), -1);
    assert_eq!(cob_get_param_scale(1), 0);
    assert_eq!(cob_get_param_size(1), -1);
    assert_eq!(cob_get_param_sign(1), -1);
    assert_eq!(cob_get_param_constant(1), -1);
    assert_eq!(cob_get_param_right(1), -1);
    assert_eq!(cob_get_s64_param(1), 0);
    assert_eq!(cob_put_s64_param(1, 10), -1);

    let mut bin4 = 123_i32.to_ne_bytes();
    let mut ed_trail = *b" 012.34-";
    let mut ed_lead = *b"+012.34";
    let mut picx_just = *b"      ";
    let mut grp_buf = *b"GRPVAL";
    let lit_ro = *b"999";
    let meta = [
        bin4.as_mut_ptr() as u64,
        pack_explicit_meta(
            4,
            COB_TYPE_NUMERIC_BINARY,
            9,
            0,
            0,
            ExplicitMetaFlags::NONE,
            0x11,
        ),
        ed_trail.as_mut_ptr() as u64,
        pack_explicit_meta(
            8,
            COB_TYPE_NUMERIC_EDITED,
            5,
            2,
            0,
            ExplicitMetaFlags::NONE,
            0x01,
        ),
        ed_lead.as_mut_ptr() as u64,
        pack_explicit_meta(
            7,
            COB_TYPE_NUMERIC_EDITED,
            5,
            2,
            0,
            ExplicitMetaFlags::NONE,
            0x05,
        ),
        picx_just.as_mut_ptr() as u64,
        pack_explicit_meta(
            6,
            COB_TYPE_ALPHANUMERIC,
            0,
            0,
            0,
            ExplicitMetaFlags::NONE,
            0x08,
        ),
        grp_buf.as_mut_ptr() as u64,
        pack_explicit_meta(6, COB_TYPE_GROUP, 0, 0, 0, ExplicitMetaFlags::NONE, 0),
        lit_ro.as_ptr() as u64,
        pack_explicit_meta(
            3,
            COB_TYPE_NUMERIC_DISPLAY,
            3,
            0,
            5,
            ExplicitMetaFlags::NONE,
            0,
        ),
        0_u64,
        0_u64,
    ];
    cob_call_params.store(6, Ordering::SeqCst);

    // SAFETY: Stack buffers outlive `coblang_rt_push_call_frame`..`coblang_rt_pop_call_frame`.
    unsafe {
        let sv = coblang_rt_push_call_frame(core::ptr::null(), c"CSUB".as_ptr(), 7, meta.as_ptr());
        assert_eq!(cob_get_num_params(), 6);
        assert_eq!(cob_get_param_type(1), i32::from(COB_TYPE_NUMERIC_COMP5));
        assert_eq!(cob_get_param_type(4), i32::from(COB_TYPE_ALPHANUMERIC));
        assert_eq!(cob_get_param_digits(1), 9);
        assert_eq!(cob_get_param_scale(2), 2);
        assert_eq!(cob_get_param_size(4), 6);
        assert_eq!(cob_get_param_sign(1), 1);
        assert_eq!(cob_get_param_constant(6), 1);
        assert_eq!(cob_get_param_right(4), 1);
        assert_eq!(cob_get_s64_param(1), 123);
        assert_eq!(cob_put_s64_param(1, -456), 0);
        assert_eq!(cob_get_s64_param(1), -456);
        for (idx, val) in [(2, -123_456), (2, 7), (3, 42), (3, -42)] {
            assert_eq!(cob_put_s64_param(idx, val), 0);
        }
        assert_eq!(cob_put_s64_param(4, 1), -1);
        assert_eq!(cob_put_s64_param(6, 1), -1);

        run_picx_and_grp_param_checks(&picx_just, &grp_buf);

        run_pinned_cob_field_accessor_checks(bin4.as_mut_ptr());
        let _ignored = coblang_rt_pop_call_frame(sv, 0);
    }
}

/// Exercises `cob_get_param_field`, `cob_get_field_*`, and `cob_put_field_str` inside an active frame.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_get_param_field` and `cob_get/put_field_*`."
)]
/// Helper `run_pinned_cob_field_accessor_checks`.
///
/// # Arguments
///
/// * `bin4_ptr` - Test `*mut u8` bin4 ptr argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn run_pinned_cob_field_accessor_checks(bin4_ptr: *mut u8) {
    // SAFETY: Called while `CSUB` frame with 6 parameters is active.
    unsafe {
        assert!(cob_get_param_field(99, core::ptr::null()).is_null());
        let pf1 = cob_get_param_field(1, c"CSUB".as_ptr());
        let pf2 = cob_get_param_field(2, core::ptr::null());
        let pf5 = cob_get_param_field(5, core::ptr::null());
        let pf6 = cob_get_param_field(6, core::ptr::null());
        assert_eq!(cob_get_field_type(core::ptr::null()), -1);
        assert_eq!(cob_get_field_type(pf1), i32::from(COB_TYPE_NUMERIC_COMP5));
        assert_eq!(cob_get_field_digits(core::ptr::null()), -1);
        assert_eq!(cob_get_field_digits(pf1), 9);
        assert_eq!(cob_get_field_scale(core::ptr::null()), 0);
        assert_eq!(cob_get_field_scale(pf2), 2);
        assert_eq!(cob_get_field_size(core::ptr::null()), -1);
        assert_eq!(cob_get_field_size(pf5), 6);
        assert_eq!(cob_get_field_sign(core::ptr::null()), -1);
        assert_eq!(cob_get_field_sign(pf1), 1);
        assert_eq!(cob_get_field_constant(core::ptr::null()), -1);
        assert_eq!(cob_get_field_constant(pf6), 1);

        let no_attr_fld = CobField {
            size: 4,
            data: bin4_ptr,
            attr: core::ptr::null(),
        };
        assert_eq!(
            cob_get_field_type(&raw const no_attr_fld),
            i32::from(COB_TYPE_ALPHANUMERIC)
        );
        assert_eq!(cob_get_field_digits(&raw const no_attr_fld), 0);
        assert_eq!(cob_get_field_scale(&raw const no_attr_fld), 0);
        assert_eq!(cob_get_field_sign(&raw const no_attr_fld), 0);
        assert_eq!(cob_get_field_constant(&raw const no_attr_fld), 0);

        let mut fstr_buf = [0 as c_char; 32];
        assert!(cob_get_field_str(core::ptr::null(), fstr_buf.as_mut_ptr(), 32).is_null());
        assert!(!cob_get_field_str(pf1, fstr_buf.as_mut_ptr(), 32).is_null());
        assert!(!cob_get_field_str(pf5, fstr_buf.as_mut_ptr(), 32).is_null());
        assert!(cob_get_field_str_buffered(core::ptr::null()).is_null());
        assert!(!cob_get_field_str_buffered(pf1).is_null());

        assert_eq!(cob_put_field_str(core::ptr::null(), c"1".as_ptr()), -1);
        assert_eq!(cob_put_field_str(pf6, c"1".as_ptr()), -1);
        assert_eq!(cob_put_field_str(pf1, c"not_a_num".as_ptr()), -1);
        assert_eq!(cob_put_field_str(pf1, c"789".as_ptr()), 0);
        assert_eq!(cob_put_field_str(pf2, c"-12.34".as_ptr()), 0);
        assert_eq!(cob_put_field_str(pf5, c"HELLO".as_ptr()), 0);
        assert_eq!(
            cob_put_field_str(&raw const no_attr_fld, c"ABCD".as_ptr()),
            0
        );
    }
}

/// Exercises invalid `cob_get_field_value` syntax, `cob_put_field_value`, and `cob_watch_*` on active `SYMMOD10G` symbols.
///
/// # Arguments
///
/// * `vbuf` - Scratch 64-byte output C-string buffer.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `cob_get_field_value`, `cob_put_field_value`, and `cob_watch_*` FFI functions."
)]
pub(super) fn verify_symbol_wire_errors_put_and_watchpoints(vbuf: &mut [c_char; 64]) {
    // SAFETY: Caller keeps `SYMMOD10G` backing stack storage live and `vbuf`/`wmod`/`wfld` are valid stack buffers.
    unsafe {
        for bad_expr in [
            c"NO_SUCH",
            c"ELEM ((1))",
            c"ELEM )1(",
            c"ELEM (1",
            c"ELEM (1) EXTRA",
            c"ELEM BADKW GRP1",
            c"ELEM OF NOANC (1)",
            c"ELEM",
            c"ELEM (9)",
            c"ELEM (1) (1:1) (2:1)",
            c"ELEM (1:1) (1)",
            c"ELEM (1) (9:)",
        ] {
            assert_eq!(
                cob_get_field_value(core::ptr::null(), bad_expr.as_ptr(), 64, vbuf.as_mut_ptr()),
                1
            );
        }

        assert_eq!(
            cob_put_field_value(core::ptr::null(), core::ptr::null(), 0, c"X".as_ptr()),
            1
        );
        assert_eq!(
            cob_put_field_value(core::ptr::null(), c"NO_SUCH".as_ptr(), 0, c"X".as_ptr()),
            1
        );
        assert_eq!(
            cob_put_field_value(core::ptr::null(), c"SNUM".as_ptr(), 0, c"56.78".as_ptr()),
            0
        );
        assert_eq!(
            cob_watch_field_value(core::ptr::null(), core::ptr::null()),
            1
        );
        assert_eq!(
            cob_watch_field_value(core::ptr::null(), c"SNUM".as_ptr()),
            0
        );
        assert_eq!(
            cob_watch_field_value(c"SYMMOD10G".as_ptr(), c"NO_SUCH".as_ptr()),
            0
        );
        let mut wmod = [0 as c_char; 32];
        let mut wfld = [0 as c_char; 128];
        assert_eq!(cob_watch_check(wmod.as_mut_ptr(), wfld.as_mut_ptr()), 0);
        assert_eq!(
            cob_put_field_value(core::ptr::null(), c"SNUM".as_ptr(), 0, c"-01.25".as_ptr()),
            0
        );
        assert_eq!(cob_watch_check(wmod.as_mut_ptr(), wfld.as_mut_ptr()), 1);
    }
}

/// Exercises live symbol wire (`-8`), `cob_get/put_field_value`, and `cob_watch_*` watchpoint APIs.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `-8` symbol wire, `cob_get/put_field_value`, and `cob_watch_*`."
)]
pub(super) fn run_symbol_wire_and_watchpoint_checks() {
    let mut ws_area = [b' '; 32];
    if let Some(s) = ws_area.get_mut(..12) {
        s.copy_from_slice(b"AABBCCDDEEFF");
    }
    if let Some(s) = ws_area.get_mut(12..14) {
        s.copy_from_slice(b"02");
    }
    if let Some(s) = ws_area.get_mut(14..18) {
        s.copy_from_slice(b"123M");
    }
    let mut lnk_target = *b"LINKDATA";
    let lnk_slot: usize = lnk_target.as_mut_ptr() as usize;
    let anylen_val: u64 = 6;
    let addr_table = [
        ws_area.as_mut_ptr() as u64,
        (&raw const lnk_slot) as u64,
        (&raw const anylen_val) as u64,
    ];
    let wire_text = concat!(
        "SYMMOD10G\n",
        "BAD_SHORT_LINE\n",
        "ELEM\tGRP1,ROOT\t0\t0\t0\t4\t-1\t3:4\t33\t0\t0\t0\n",
        "SUB\t\t0\t0\t12\t2\t-1\t\t16\t2\t0\t0\n",
        "SNUM\t\t0\t0\t14\t4\t-1\t\t16\t4\t2\t1\n",
        "LNKFLD\t\t1\t1\t0\t8\t2\t\t33\t0\t0\t0\n",
    );
    let mut reg_pkt = [
        wire_text.as_ptr() as u64,
        wire_text.len() as u64,
        addr_table.as_ptr() as u64,
        addr_table.len() as u64,
    ];
    // SAFETY: Validated `reg_pkt`, output character buffers, and watchpoint buffers.
    unsafe {
        let _ignored = coblang_rt_get_call_param((-8_i64).cast_unsigned(), reg_pkt.as_mut_ptr());
        let sv_sym = coblang_rt_push_call_frame(
            c"SYMMOD10G\tsym.cob:8".as_ptr(),
            c"CSUB".as_ptr(),
            0,
            core::ptr::null(),
        );
        let mut vbuf = [0 as c_char; 64];
        assert_eq!(
            cob_get_field_value(core::ptr::null(), core::ptr::null(), 64, vbuf.as_mut_ptr()),
            1
        );
        assert_eq!(
            cob_get_field_value(
                core::ptr::null(),
                c"ELEM OF GRP1 (SUB) (2:2)".as_ptr(),
                64,
                vbuf.as_mut_ptr()
            ),
            0
        );
        assert_eq!(CStr::from_ptr(vbuf.as_ptr()).to_bytes(), b"CD");
        assert_eq!(
            cob_get_field_value(
                c"SYMMOD10G".as_ptr(),
                c"ELEM IN ROOT (1) (2:)".as_ptr(),
                64,
                vbuf.as_mut_ptr()
            ),
            0
        );
        assert_eq!(CStr::from_ptr(vbuf.as_ptr()).to_bytes(), b"ABB");
        assert_eq!(
            cob_get_field_value(core::ptr::null(), c"SNUM".as_ptr(), 64, vbuf.as_mut_ptr()),
            0
        );
        assert_eq!(CStr::from_ptr(vbuf.as_ptr()).to_bytes(), b"-12.34");
        assert_eq!(
            cob_get_field_value(core::ptr::null(), c"LNKFLD".as_ptr(), 64, vbuf.as_mut_ptr()),
            0
        );
        assert_eq!(CStr::from_ptr(vbuf.as_ptr()).to_bytes(), b"LINKDA");
        verify_symbol_wire_errors_put_and_watchpoints(&mut vbuf);
        let _ignored = coblang_rt_pop_call_frame(sv_sym, 0);
    }
}

/// Exercises `CBL_GET_PROGRAM_INFO` functions `0..=3` across call frames, M12 stack entries, and `COB_DISABLE_WARNINGS`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `CBL_GET_PROGRAM_INFO` and warning suppression."
)]
pub(super) fn run_cbl_get_program_info_and_warn_checks() {
    // SAFETY: `pblk` is 28 writable bytes; `nbuf` and `nlen` are valid stack buffers.
    unsafe {
        assert_eq!(
            CBL_GET_PROGRAM_INFO(
                0,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut()
            ),
            255
        );
        let sv1 = coblang_rt_push_call_frame(
            c"ROOT_GPI".as_ptr(),
            c"MID_GPI".as_ptr(),
            0,
            core::ptr::null(),
        );
        let sv2 = coblang_rt_push_call_frame(
            c"MID_GPI".as_ptr(),
            c"LEAF_GPI".as_ptr(),
            0,
            core::ptr::null(),
        );
        let mut pblk = [0_u8; 28];
        core::ptr::write_unaligned(pblk.as_mut_ptr().add(4).cast::<u32>(), 3);
        let mut nbuf = [0_u8; 12];
        let mut nlen = 12_u32;
        assert_eq!(
            CBL_GET_PROGRAM_INFO(0, pblk.as_mut_ptr(), nbuf.as_mut_ptr(), &raw mut nlen),
            0
        );
        assert_eq!(nlen, 8);
        assert_eq!(&nbuf, b"LEAF_GPI    ");

        core::ptr::write_unaligned(pblk.as_mut_ptr().add(4).cast::<u32>(), 7);
        nlen = 12;
        assert_eq!(
            CBL_GET_PROGRAM_INFO(2, pblk.as_mut_ptr(), nbuf.as_mut_ptr(), &raw mut nlen),
            0
        );
        assert_eq!(&nbuf, b"MID_GPI\0\0\0\0\0");
        nlen = 12;
        assert_eq!(
            CBL_GET_PROGRAM_INFO(2, pblk.as_mut_ptr(), nbuf.as_mut_ptr(), &raw mut nlen),
            0
        );
        assert_eq!(
            CBL_GET_PROGRAM_INFO(2, pblk.as_mut_ptr(), nbuf.as_mut_ptr(), &raw mut nlen),
            500
        );
        assert_eq!(
            CBL_GET_PROGRAM_INFO(
                0,
                pblk.as_mut_ptr(),
                nbuf.as_mut_ptr(),
                core::ptr::null_mut()
            ),
            0
        );
        for (func, exp) in [(1, 0), (3, 0), (99, 255)] {
            assert_eq!(
                CBL_GET_PROGRAM_INFO(
                    func,
                    pblk.as_mut_ptr(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut()
                ),
                exp
            );
        }
        let _ignored = coblang_rt_pop_call_frame(sv2, 0);
        let _ignored = coblang_rt_pop_call_frame(sv1, 0);

        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_enter_module(
            b"M12A".as_ptr(),
            4,
            b"a.cob".as_ptr(),
            5,
        );
        let mut pblk2 = [0_u8; 28];
        core::ptr::write_unaligned(pblk2.as_mut_ptr().add(4).cast::<u32>(), 2);
        let mut nbuf2 = [0_u8; 8];
        let mut nlen2 = 8_u32;
        assert_eq!(
            CBL_GET_PROGRAM_INFO(0, pblk2.as_mut_ptr(), nbuf2.as_mut_ptr(), &raw mut nlen2),
            0
        );
        assert_eq!(&nbuf2, b"M12A    ");
        let _ignored = coblang_rt::m12_abi::coblang_rt_m12_leave_module();

        std::env::set_var("COB_DISABLE_WARNINGS", "1");
        assert_eq!(cob_put_s64_param(99, 0), -1);
        std::env::remove_var("COB_DISABLE_WARNINGS");
    }
}

/// Covers Group 5 & 6: all `cob_get/put_*_param`, `cob_get/put_field_*`, `store_numeric_edited_in_place`,
/// `register_module_symbol_wire` (`-8`), `cob_get/put_field_value`, `cob_watch_*`, and `CBL_GET_PROGRAM_INFO`.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn lifecycle_param_field_accessors_symbols_watch_and_gpi_coverage() {
    let _serial = serial_lock();
    with_c_abi_state(|st| {
        st.reset();
        st.stop_run_exit_enabled = false;
    });
    run_param_and_field_accessor_checks();
    run_symbol_wire_and_watchpoint_checks();
    run_cbl_get_program_info_and_warn_checks();
    _ = (
        COB_FLAG_BINARY_SWAP,
        COB_FLAG_SIGN_SEPARATE,
        COB_TYPE_NUMERIC_PACKED,
    );
}

/// Failing pipe factory for `open_stderr_tee_pipe_with` error-branch coverage.
///
/// # Errors
///
/// Returns `io::Error` if an underlying filesystem or I/O stream operation fails.
pub(super) fn failing_pipe_factory() -> std::io::Result<(std::io::PipeReader, std::io::PipeWriter)>
{
    Err(std::io::Error::other("synthetic pipe failure"))
}

/// Compiles and probes shared-library `EXT10G` (matching entrypoint) and `NOEP10G` (missing entrypoint) in `tmp_dir`.
///
/// # Arguments
///
/// * `tmp_dir` - Scratch directory for temporary C sources and shared libraries.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Exercises `COB_LIBRARY_PATH` dynamic loading and missing-entrypoint checks."
)]
pub(super) fn run_edge_compiled_dylib_call_checks(tmp_dir: &std::path::Path) {
    let c_src = tmp_dir.join("ext10g.c");
    let noep_src = tmp_dir.join("noep10g.c");
    let ext_so = tmp_dir.join(if cfg!(windows) {
        "EXT10G.dll"
    } else if cfg!(target_os = "macos") {
        "EXT10G.dylib"
    } else {
        "EXT10G.so"
    });
    let noep_so = tmp_dir.join(if cfg!(windows) {
        "NOEP10G.dll"
    } else if cfg!(target_os = "macos") {
        "NOEP10G.dylib"
    } else {
        "NOEP10G.so"
    });
    let _ignored = fs::write(
        &c_src,
        b"#ifdef _WIN32\n__declspec(dllexport)\n#endif\nint EXT10G(void) { return 31; }\n",
    );
    let _ignored = fs::write(
        &noep_src,
        b"#ifdef _WIN32\n__declspec(dllexport)\n#endif\nint OTHER_ONLY(void) { return 0; }\n",
    );
    let cc1 = compile_test_c_shared(&c_src, &ext_so);
    let cc2 = compile_test_c_shared(&noep_src, &noep_so);
    if cc1 && cc2 {
        let mut dummy_jb = 0_usize;
        // SAFETY: Serialized under `serial_lock`.
        unsafe {
            std::env::set_var("COB_LIBRARY_PATH", tmp_dir.to_string_lossy().as_ref());
            assert_eq!(
                coblang_rt_call_invoke(
                    c"M".as_ptr(),
                    b"EXT10G".as_ptr(),
                    6,
                    4,
                    0,
                    core::ptr::null(),
                    core::ptr::null_mut()
                ),
                0
            );
            cob_enter_exception_check((&raw mut dummy_jb).cast(), Some(test_siglongjmp_bridge));
            assert_eq!(
                cob_call_checked_inner(c"NOEP10G".as_ptr(), 0, core::ptr::null()),
                -1
            );
            let _ignored = cob_finish_exception_check(0);
            assert_eq!(
                cob_call_c_host(c"NOEP10G".as_ptr(), 0, core::ptr::null()),
                -1
            );
            assert_eq!(
                coblang_rt_call_invoke(
                    c"M".as_ptr(),
                    b"NOEP10G".as_ptr(),
                    7,
                    0,
                    0,
                    core::ptr::null(),
                    core::ptr::null_mut()
                ),
                -1
            );
            std::env::remove_var("COB_LIBRARY_PATH");
        }
    }
}
