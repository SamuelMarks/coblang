//! Shared test helper functions `helpers_ext_1` for `fileio_sort_abi_suite`.

use super::*;

/// Appends binary, float, national, and index edge-width sort keys onto `keys`.
///
/// # Arguments
///
/// * `keys` - Target [`RuntimeTableSortKey`] vector to extend.
/// * `d4` - Four-digit [`DigitCount`].
pub(super) fn append_binary_float_edge_keys(keys: &mut Vec<RuntimeTableSortKey>, d4: DigitCount) {
    keys.extend([
        make_sort_key(
            31,
            4,
            HirSortDirection::Ascending,
            HirType::BinaryInt {
                byte_width: 4,
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::FullBinaryRange,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            35,
            3,
            HirSortDirection::Ascending,
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            38,
            3,
            HirSortDirection::Ascending,
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            41,
            3,
            HirSortDirection::Ascending,
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            44,
            3,
            HirSortDirection::Ascending,
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            47,
            3,
            HirSortDirection::Ascending,
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            50,
            3,
            HirSortDirection::Ascending,
            HirType::National {
                char_len: 1,
                justified: JustifiedSpec::Left,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            53,
            17,
            HirSortDirection::Ascending,
            HirType::Index,
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            70,
            2,
            HirSortDirection::Ascending,
            HirType::BinaryInt {
                byte_width: 4,
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: Signedness::Signed,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::TruncateToPic,
            },
            OverpunchDialect::AsciiGnu,
        ),
    ]);
}

/// Verifies null and malformed wire-spec pointer guards across all `coblang_rt_file_*` entrypoints.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn check_fileio_null_and_malformed_specs() {
    let mut buf = [0_u8; 8];
    // SAFETY: Intentional null-pointer and malformed-spec boundary tests across every C-ABI entrypoint.
    unsafe {
        for (sp, sl) in [(ptr::null(), 4_usize), (b"bad".as_ptr(), 3_usize)] {
            assert_eq!(
                coblang_rt_file_open(sp, sl, ptr::null(), 0, 0, 0, 0, 0, 0, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_close(sp, sl, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_read(
                    sp,
                    sl,
                    buf.as_mut_ptr(),
                    8,
                    0,
                    0,
                    ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    0
                ),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_write(sp, sl, buf.as_ptr(), 8, 0, 0, 0, 0, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_rewrite(sp, sl, buf.as_ptr(), 8, 0, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_delete(sp, sl, buf.as_ptr(), 8, 0, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_delete_physical(sp, sl, ptr::null(), 0, 0, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_start(
                    sp,
                    sl,
                    buf.as_ptr(),
                    8,
                    0,
                    0,
                    ptr::null(),
                    0,
                    0,
                    0,
                    ptr::null_mut(),
                    0
                ),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(
                coblang_rt_file_unlock(sp, sl, ptr::null_mut(), 0),
                POST_IO_FATAL_ABORT
            );
            assert_eq!(coblang_rt_file_set_linage(sp, sl, 4, 2, 1, 1), 0);
        }
        set_suppress_fatal_exit_for_tests(true);
        assert_eq!(coblang_rt_file_fatal_abort(ptr::null(), 4), 1);
        set_suppress_fatal_exit_for_tests(false);
    }
}

/// Verifies `SharingMode::ReadOnly` (`"37"`) and `HirFileLockMode::Exclusive` (`"61"`) contention in `dir`.
///
/// # Arguments
///
/// * `dir` - Temporary scratch directory path.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn check_fileio_sharing_and_lock_contention(dir: &std::path::Path) {
    let mut st = *b"00";
    let p_sh = dir.join("shared.dat");
    let mut s1 = base_spec(
        9,
        1,
        HirFileOrganization::Sequential,
        p_sh.to_str().unwrap_or("shared.dat"),
    );
    s1.lock_mode = HirFileLockMode::Exclusive;
    let mut s2 = base_spec(
        9,
        2,
        HirFileOrganization::Sequential,
        p_sh.to_str().unwrap_or("shared.dat"),
    );
    s2.sharing_mode = Some(coblang_hir::HirFileSharingMode::ReadOnly);
    let sb1 = encode_file_connector_spec(&s1);
    let sb2 = encode_file_connector_spec(&s2);

    // SAFETY: Valid local slices/buffers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            sb2.as_ptr(),
            sb2.len(),
            ptr::null(),
            0,
            1,
            6,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"37");

        let _ignored = coblang_rt_file_open(
            sb1.as_ptr(),
            sb1.len(),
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
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_open(
            sb2.as_ptr(),
            sb2.len(),
            ptr::null(),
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
        assert_eq!(&st, b"61");
        let _ignored = coblang_rt_file_delete_physical(
            sb2.as_ptr(),
            sb2.len(),
            ptr::null(),
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"61");
        let _ignored = coblang_rt_file_close(sb1.as_ptr(), sb1.len(), 0, st.as_mut_ptr(), 0);
    }
}

/// Writes duplicate alternate keys to `dsb` and asserts status `"02"`.
///
/// # Arguments
///
/// * `dsb` - Encoded duplicate-alt-key [`FileConnectorWireSpec`] byte slice.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn check_fileio_dup02_writes(dsb: &[u8]) {
    let mut st = *b"00";
    // SAFETY: Valid local slices/buffers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            dsb.as_ptr(),
            dsb.len(),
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
            dsb.as_ptr(),
            dsb.len(),
            b"0001SAME".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            dsb.as_ptr(),
            dsb.len(),
            b"0002SAME".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"02");
        let _ignored = coblang_rt_file_close(dsb.as_ptr(), dsb.len(), 0, st.as_mut_ptr(), 0);
    }
}

/// Exercises `-fcallfh` routing on `INDEXED` connectors across `OPEN`, `WRITE`, `START`, `READ`, `REWRITE`, `DELETE`, `UNLOCK`, and `CLOSE`.
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_callfh_indexed_verbs(dir: &std::path::Path) {
    let idx_path = dir.join("cfh_idx.dat");
    let mut spec = base_spec(
        801,
        1,
        HirFileOrganization::Indexed,
        &idx_path.to_string_lossy(),
    );
    spec.access_mode = HirFileAccessMode::Dynamic;
    spec.assign = WireAssignKind::DynamicBuffer;
    spec.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    spec.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 4,
        }],
        duplicates: HirDuplicateKeyPolicy::WithDuplicates,
        suppression: None,
    }];
    let sb = encode_file_connector_spec(&spec);
    let dyn_bytes = idx_path.to_string_lossy().into_owned().into_bytes();
    let mut st = *b"00";

    // SAFETY: All pointers/lengths reference valid stack/heap buffers in scope.
    unsafe {
        // Missing input open (`is_open == false`) + `dyn_opt == None` on `DynamicBuffer`.
        let _ignored = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            ptr::null(),
            0,
            0,
            1,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        // `CLOSE` on already-closed connector (`was_closed == true`, `disp_code == 4`, `COB_TRACE_IO` active).
        let _ignored = coblang_rt_file_close(sb.as_ptr(), sb.len(), 4, st.as_mut_ptr(), 1);

        // `OPEN OUTPUT` (`opt_code == 1`) with `dyn_opt == Some`.
        let _ignored = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            dyn_bytes.as_ptr(),
            dyn_bytes.len(),
            1,
            1,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        for rec in [b"K001ALT1", b"K002ALT2"] {
            let _ignored = coblang_rt_file_write(
                sb.as_ptr(),
                sb.len(),
                rec.as_ptr(),
                8,
                0,
                0,
                0,
                1,
                0,
                st.as_mut_ptr(),
                0,
            );
            assert_eq!(&st, b"00");
        }
        let _ignored = coblang_rt_file_close(sb.as_ptr(), sb.len(), 0, st.as_mut_ptr(), 1);
        assert_eq!(&st, b"00");
    }
    exercise_callfh_indexed_start_and_read(&sb, &dyn_bytes);
}

/// Exercises `-fcallfh` `OPEN INPUT`/`OPEN I-O`, `START`, `READ`, `REWRITE`, `DELETE`, `UNLOCK`, and `DELETE FILE`.
///
/// # Arguments
///
/// * `sb` - Encoded `INDEXED` [`FileConnectorWireSpec`] bytes.
/// * `dyn_bytes` - Dynamic file path bytes.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_callfh_indexed_start_and_read(sb: &[u8], dyn_bytes: &[u8]) {
    let mut st = *b"00";
    // SAFETY: `sb` and `dyn_bytes` reference valid slices for the duration of this call.
    unsafe {
        // `OPEN INPUT` (`opt_code == 2`) + `CLOSE` then `OPEN I-O` (`mode == 2`).
        let _ignored = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            dyn_bytes.as_ptr(),
            dyn_bytes.len(),
            0,
            2,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(sb.as_ptr(), sb.len(), 0, st.as_mut_ptr(), 1);
        let _ignored = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            dyn_bytes.as_ptr(),
            dyn_bytes.len(),
            2,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );

        let rbuf = [b' '; 8];
        let short_buf = [b' '; 2];
        // `START` across `start_kind` 0..=5, primary/alt/out-of-range `key_idx`, short & full `rec_slice`, and `None` `explicit_key`.
        for (sk, kidx, ek_opt, slice_ref) in [
            (0_i32, 0_i32, Some(&b"K001"[..]), &rbuf[..]),
            (1, 1, Some(&b"ALT1"[..]), &short_buf[..]),
            (2, 5, Some(&b"K001"[..]), &rbuf[..]),
            (3, 0, None, &rbuf[..]),
            (4, 0, Some(&b"K002"[..]), &rbuf[..]),
            (5, 0, None, &rbuf[..]),
        ] {
            let (kp, kl) = ek_opt.map_or((ptr::null(), 0), |s| (s.as_ptr(), s.len()));
            let _ignored = coblang_rt_file_start(
                sb.as_ptr(),
                sb.len(),
                slice_ref.as_ptr(),
                slice_ref.len(),
                sk,
                kidx,
                kp,
                kl,
                0,
                1,
                st.as_mut_ptr(),
                0,
            );
        }
    }
    exercise_callfh_indexed_read_and_mutate(sb, dyn_bytes);
}

/// Exercises `-fcallfh` `READ` (`Next`/`Previous`/`Random`), `REWRITE`, `DELETE`, `UNLOCK`, `CLOSE`, and `DELETE FILE`.
///
/// # Arguments
///
/// * `sb` - Encoded `INDEXED` [`FileConnectorWireSpec`] bytes.
/// * `dyn_bytes` - Dynamic file path bytes.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_callfh_indexed_read_and_mutate(sb: &[u8], dyn_bytes: &[u8]) {
    let mut st = *b"00";
    let mut rbuf = [b' '; 8];
    // SAFETY: `sb`, `dyn_bytes`, `rbuf`, and `st` are valid buffers in scope.
    unsafe {
        // `READ` Next (`0`), Previous (`1`), Random (`2`) on primary (`0`), alt (`1`), out-of-range (`9`), None, and missing (`23`).
        let _ignored = coblang_rt_file_read(
            sb.as_ptr(),
            sb.len(),
            rbuf.as_mut_ptr(),
            8,
            0,
            0,
            ptr::null(),
            0,
            0,
            0,
            1,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(coblang_rt_file_last_rec_len(), 8);
        let _ignored = coblang_rt_file_read(
            sb.as_ptr(),
            sb.len(),
            rbuf.as_mut_ptr(),
            8,
            1,
            0,
            ptr::null(),
            0,
            0,
            0,
            1,
            st.as_mut_ptr(),
            0,
        );
        for (kidx, ek_opt) in [
            (0_i32, Some(&b"K001"[..])),
            (1, Some(&b"ALT2"[..])),
            (9, Some(&b"K001"[..])),
            (0, None),
            (0, Some(&b"ZZZZ"[..])),
        ] {
            let (kp, kl) = ek_opt.map_or((ptr::null(), 0), |s| (s.as_ptr(), s.len()));
            let _ignored = coblang_rt_file_read(
                sb.as_ptr(),
                sb.len(),
                rbuf.as_mut_ptr(),
                8,
                2,
                kidx,
                kp,
                kl,
                0,
                0,
                1,
                st.as_mut_ptr(),
                0,
            );
        }

        // `REWRITE`, `DELETE`, `UNLOCK`, `CLOSE`, and `DELETE FILE`.
        rbuf.copy_from_slice(b"K001ALT9");
        let _ignored = coblang_rt_file_rewrite(
            sb.as_ptr(),
            sb.len(),
            rbuf.as_ptr(),
            8,
            0,
            1,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_delete(
            sb.as_ptr(),
            sb.len(),
            b"K002ALT2".as_ptr(),
            8,
            0,
            1,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_unlock(sb.as_ptr(), sb.len(), st.as_mut_ptr(), 1);
        let _ignored = coblang_rt_file_close(sb.as_ptr(), sb.len(), 0, st.as_mut_ptr(), 1);
        let _ignored = coblang_rt_file_delete_physical(
            sb.as_ptr(),
            sb.len(),
            dyn_bytes.as_ptr(),
            dyn_bytes.len(),
            1,
            st.as_mut_ptr(),
            0,
        );
    }
}

/// Sets an in-process runtime environment variable via `DISPLAY UPON ENVIRONMENT-NAME`/`ENVIRONMENT-VALUE`.
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `val` - Environment variable value.
#[expect(unsafe_code, reason = "Stages UTF-8 slices into display env ABI.")]
pub(super) fn set_rt_env_fio(key: &str, val: &str) {
    // SAFETY: `key` and `val` are valid UTF-8 byte slices.
    unsafe {
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(key.as_ptr(), key.len());
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(0);
        let _ignored = coblang_rt::coblang_rt_disp_push_raw(val.as_ptr(), val.len());
        let _ignored = coblang_rt::m10_abi::coblang_rt_disp_flush_env(1);
    }
}

/// Exercises `-fcallfh` `RELATIVE` (`Sequential` & `Dynamic`) verbs and [`custom_keep_open_callfh`].
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_callfh_relative_and_custom_cb(dir: &std::path::Path) {
    let rel_path = dir.join("cfh_rel.dat");
    let rel_seq_spec = base_spec(
        803,
        1,
        HirFileOrganization::Relative,
        &rel_path.to_string_lossy(),
    );
    let rsb_seq = encode_file_connector_spec(&rel_seq_spec);
    let mut rel_dyn_spec = rel_seq_spec;
    rel_dyn_spec.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 803,
        owner_fc: 2,
    };
    rel_dyn_spec.access_mode = HirFileAccessMode::Dynamic;
    let rsb_dyn = encode_file_connector_spec(&rel_dyn_spec);
    let mut st = *b"00";

    // SAFETY: `rsb_seq`, `rsb_dyn`, and `st` are valid buffers in scope.
    unsafe {
        let _ignored = coblang_rt_file_open(
            rsb_seq.as_ptr(),
            rsb_seq.len(),
            ptr::null(),
            0,
            1,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            rsb_seq.as_ptr(),
            rsb_seq.len(),
            b"RELREC01".as_ptr(),
            8,
            0,
            0,
            0,
            1,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(coblang_rt_file_last_rel_key(), 1);
        let _ignored =
            coblang_rt_file_close(rsb_seq.as_ptr(), rsb_seq.len(), 0, st.as_mut_ptr(), 1);
    }
    exercise_callfh_rel_dyn_and_custom_cb(&rsb_dyn);
}

/// Exercises `-fcallfh` dynamic `RELATIVE` `WRITE`/`START`/`READ` and [`custom_keep_open_callfh`] `CLOSE`/`OPEN`.
///
/// # Arguments
///
/// * `rsb_dyn` - Encoded dynamic `RELATIVE` [`FileConnectorWireSpec`] bytes.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_callfh_rel_dyn_and_custom_cb(rsb_dyn: &[u8]) {
    use coblang_rt::{coblang_rt_register_callfh, fileio_abi::test_support::set_callfh_to_extfh};

    let mut st = *b"00";
    // SAFETY: `rsb_dyn` and `st` are valid buffers in scope.
    unsafe {
        let _ignored = coblang_rt_file_open(
            rsb_dyn.as_ptr(),
            rsb_dyn.len(),
            ptr::null(),
            0,
            2,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            rsb_dyn.as_ptr(),
            rsb_dyn.len(),
            b"RELREC02".as_ptr(),
            8,
            0,
            0,
            2,
            1,
            0,
            st.as_mut_ptr(),
            0,
        );
        let mut rbuf = [0_u8; 8];
        for rk in [99_i64, 1] {
            let _ignored = coblang_rt_file_start(
                rsb_dyn.as_ptr(),
                rsb_dyn.len(),
                rbuf.as_ptr(),
                8,
                0,
                0,
                ptr::null(),
                0,
                rk,
                1,
                st.as_mut_ptr(),
                0,
            );
        }
        for rk_mode in [0_i32, 2] {
            let _ignored = coblang_rt_file_read(
                rsb_dyn.as_ptr(),
                rsb_dyn.len(),
                rbuf.as_mut_ptr(),
                8,
                rk_mode,
                0,
                ptr::null(),
                0,
                1,
                0,
                1,
                st.as_mut_ptr(),
                0,
            );
        }
        coblang_rt_register_callfh(Some(custom_keep_open_callfh));
        let _ignored =
            coblang_rt_file_close(rsb_dyn.as_ptr(), rsb_dyn.len(), 0, st.as_mut_ptr(), 1);
        let _ignored = coblang_rt_file_open(
            rsb_dyn.as_ptr(),
            rsb_dyn.len(),
            ptr::null(),
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        set_callfh_to_extfh(true);
        let _ignored =
            coblang_rt_file_close(rsb_dyn.as_ptr(), rsb_dyn.len(), 0, st.as_mut_ptr(), 1);
    }
    set_callfh_to_extfh(false);
    // SAFETY: `rsb_dyn` and `st` are valid stack buffers; exercises `CLOSE` trace when `pm.is_none() && callfh.is_none()`.
    unsafe {
        let _ignored =
            coblang_rt_file_close(rsb_dyn.as_ptr(), rsb_dyn.len(), 0, st.as_mut_ptr(), 1);
    }
}

/// Exercises `peek_wire_registry_key` malformed tags/lengths, `UnitOwned::to_diag_string`, and `mark_tx_connector_dirty`.
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_phase7_wire_keys_and_tx_dirty(dir: &std::path::Path) {
    use coblang_rt::fileio_abi::test_support::exercise_internal_fallbacks;

    let mut st = *b"00";
    for bad_wire in [
        &b"BAD"[..],
        &b"CBFC"[..],
        &b"CBFC\x00\x01"[..],
        &b"CBFC\x00\x01\x02\x03\x04\x05"[..],
        &b"CBFC\x00\x99\x00\x00\x00\x99\x00\x00\x00TRUNC"[..],
        &b"CBFC\x01\x01"[..],
        &b"CBFC\x01\x04\x00AB"[..],
        &b"CBFC\x01\x01\x00\xFF"[..],
        &b"CBFC\x09"[..],
    ] {
        // SAFETY: `bad_wire` and `st` are valid stack slices.
        unsafe {
            assert_eq!(
                coblang_rt_file_close(bad_wire.as_ptr(), bad_wire.len(), 0, st.as_mut_ptr(), 0),
                POST_IO_FATAL_ABORT
            );
        }
    }

    // Exercises `parsed_key = UnitOwned { 77777, 88888 }` + `ConnectorRegistryKey::UnitOwned::to_diag_string()` and `Named` fallback!
    exercise_internal_fallbacks("U:77777:88888");
    exercise_internal_fallbacks("U:77777:bad");
    exercise_internal_fallbacks("U:bad:bad");

    // Two distinct connector names sharing one path in `Extend` mode to hit `cp.dirty_file_name != Some(...)` in `mark_tx_connector_dirty`.
    let shared_tx = dir.join("shared_tx.txt");
    let mut sp_a = base_spec(
        910,
        1,
        HirFileOrganization::LineSequential,
        &shared_tx.to_string_lossy(),
    );
    sp_a.file_name = String::from("FTX-A");
    sp_a.sharing_mode = Some(coblang_hir::HirFileSharingMode::AllOther);
    let mut sp_b = base_spec(
        910,
        2,
        HirFileOrganization::LineSequential,
        &shared_tx.to_string_lossy(),
    );
    sp_b.file_name = String::from("FTX-B");
    sp_b.sharing_mode = Some(coblang_hir::HirFileSharingMode::AllOther);
    let wb_a = encode_file_connector_spec(&sp_a);
    let wb_b = encode_file_connector_spec(&sp_b);
    // SAFETY: `wb_a`, `wb_b`, and `st` are valid buffers; keep both open simultaneously so `cp.dirty` stays true!
    unsafe {
        let _ignored = coblang_rt_file_open(
            wb_a.as_ptr(),
            wb_a.len(),
            ptr::null(),
            0,
            3,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_open(
            wb_b.as_ptr(),
            wb_b.len(),
            ptr::null(),
            0,
            3,
            0,
            1,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            wb_a.as_ptr(),
            wb_a.len(),
            b"TXLINE01".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            wb_b.as_ptr(),
            wb_b.len(),
            b"TXLINE02".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(wb_a.as_ptr(), wb_a.len(), 0, st.as_mut_ptr(), 0);
        let _ignored = coblang_rt_file_close(wb_b.as_ptr(), wb_b.len(), 0, st.as_mut_ptr(), 0);
    }
}

/// Exercises null/zero pointer guards and empty-session guards on `coblang_rt_sort_drain_giving_connector`.
///
/// # Arguments
///
/// * `sp` - Encoded `FileConnectorWireSpec` bytes.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Direct C-ABI test harness calls testing null/invalid pointer guards."
)]
pub(super) fn exercise_phase7_drain_pointer_guards(sp: &[u8]) {
    let mut sd = [b' '; 8];
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Validated stack buffers and explicit null-pointer guard combinations.
    unsafe {
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp.as_ptr(),
                sp.len(),
                ptr::null_mut(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp.as_ptr(),
                sp.len(),
                ptr::null_mut(),
                0,
                0x20,
                fd.as_mut_ptr(),
                0,
                0,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp.as_ptr(),
                sp.len(),
                sd.as_mut_ptr(),
                8,
                0x20,
                ptr::null_mut(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                ptr::null(),
                4,
                ptr::null_mut(),
                0,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp.as_ptr(),
                sp.len(),
                sd.as_mut_ptr(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
    }
}

/// Exercises `sort_return != 0` early-abort guards on Phase 7 pump and drain C-ABI functions.
///
/// # Arguments
///
/// * `sp` - Encoded connector wire spec.
/// * `empty_keys_plan` - Encoded empty-keys sort plan.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_phase7_sort_return_abort_guards(sp: &[u8], empty_keys_plan: &[u8]) {
    let mut sd = [b' '; 8];
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Validated stack buffers for `sort_return != 0` abort tests.
    unsafe {
        assert_eq!(
            coblang_rt_sort_begin(empty_keys_plan.as_ptr(), empty_keys_plan.len(), 8, 8, 0),
            0
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp.as_ptr(),
                sp.len(),
                fd.as_mut_ptr(),
                8,
                st.as_mut_ptr(),
                16
            ),
            16
        );
        assert_eq!(coblang_rt_sort_end(), 16);

        assert_eq!(
            coblang_rt_sort_begin(empty_keys_plan.as_ptr(), empty_keys_plan.len(), 8, 8, 0),
            0
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp.as_ptr(),
                sp.len(),
                sd.as_mut_ptr(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                16
            ),
            16
        );
        assert_eq!(coblang_rt_sort_end(), 16);
    }
}

/// Exercises null/zero pointer guards, empty-session guards, `sort_return != 0`, and invalid plan specs on Phase 7 sort ABI functions.
///
/// # Arguments
///
/// * `dir` - Isolated scratch directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Direct C-ABI test harness calls testing null/invalid pointer guards."
)]
pub(super) fn exercise_phase7_bulk_pump_and_drain_guards(dir: &std::path::Path) {
    let dummy_path = dir.join("guard.txt");
    let sp = encode_file_connector_spec(&base_spec(
        911,
        1,
        HirFileOrganization::LineSequential,
        &dummy_path.to_string_lossy(),
    ));
    let mut st = *b"00";

    let empty_keys_plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys: Vec::new(),
    });
    let zero_key_plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys: vec![RuntimeTableSortKey {
            direction: HirSortDirection::Ascending,
            rel_offset: 0,
            byte_len: 0,
            spec: RuntimeFieldSpec {
                desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                    byte_len: 1,
                    justified: JustifiedSpec::Left,
                }),
                packed_sign_rule: PackedSignPolicy::Gnu,
            },
        }],
    });

    // SAFETY: Validated stack buffers and explicit null-pointer guard combinations.
    unsafe {
        assert_eq!(
            coblang_rt_sort_begin(zero_key_plan.as_ptr(), zero_key_plan.len(), 8, 8, 0),
            16
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp.as_ptr(),
                sp.len(),
                ptr::null_mut(),
                8,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                ptr::null(),
                4,
                ptr::null_mut(),
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(
            coblang_rt_sort_pump_using_connector(
                sp.as_ptr(),
                sp.len(),
                ptr::null_mut(),
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
    }
    exercise_phase7_drain_pointer_guards(&sp);
    exercise_phase7_sort_return_abort_guards(&sp, &empty_keys_plan);
}

/// Exercises draining while `SortSession` is still in `AcceptingInput` phase (`return 16`).
///
/// # Arguments
///
/// * `plan` - Encoded sort plan.
/// * `sp_out_fix` - Fixed output wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
pub(super) fn exercise_phase7_premature_drain_before_finish(plan: &[u8], sp_out_fix: &[u8]) {
    let mut sd = [b' '; 8];
    let mut fd = [b' '; 8];
    let mut st = *b"00";
    // SAFETY: Stack buffers and encoded wire specs remain valid across synchronous C-ABI calls.
    unsafe {
        assert_eq!(
            coblang_rt_sort_begin(
                plan.as_ptr(),
                plan.len(),
                2,
                8,
                SORT_FLAG_DUPLICATES_IN_ORDER
            ),
            0
        );
        assert_eq!(
            coblang_rt_sort_drain_giving_connector(
                sp_out_fix.as_ptr(),
                sp_out_fix.len(),
                sd.as_mut_ptr(),
                8,
                0x20,
                fd.as_mut_ptr(),
                8,
                8,
                0,
                st.as_mut_ptr(),
                0
            ),
            16
        );
        assert_eq!(coblang_rt_sort_end(), 16);
    }
}
