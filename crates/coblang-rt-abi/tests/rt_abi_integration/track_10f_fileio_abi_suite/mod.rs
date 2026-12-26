//! Modularized integration tests for `track_10f_fileio_abi_suite`.

use crate::common_locks::GLOBAL_RT_ABI_LOCK as FILEIO_ABI_LOCK;
use coblang_common::Result;
use coblang_fileio::{
    CloseDisposition, ExtfhOp, FCD2_64_BYTE_LEN, FCD3_BYTE_LEN, KdbComponent, KdbKeyEntry,
    OpenMode, StartRelation, VFILE_HEAP_OUT_OF_BOUNDS, encode_kdb_block, make_status_code,
};
use coblang_hir::{
    HirAltKeySuppression, HirDuplicateKeyPolicy, HirFileAccessMode, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirFileSharingMode, HirKeySegment,
    HirPrintAdvancingMode, HirRecordFormat,
};
use coblang_rt::fileio_abi::test_support::{
    acquire_flock_for_test, enter_module_and_arm_io_site, exercise_builtin_thunks,
    exercise_internal_fallbacks, extfh_call, file_close, file_delete, file_delete_physical,
    file_fatal_abort, file_open, file_read, file_rewrite, file_set_linage, file_start, file_unlock,
    file_write, implicit_close_warning, leave_module_and_clear_io_site, release_flock_for_test,
    run_forked_fatal_abort, set_os_env, status_description, unset_os_env, vfile_open, vfile_read,
    vfile_write, with_os_env_override, with_stdin_bytes, write_report_line,
};
use coblang_rt::fileio_abi::{
    CBL_CLOSE_VFILE, CBL_OC_COMMIT, CBL_OC_ROLLBACK, INLINE_FLAG_HAS_NOT_ON, INLINE_FLAG_HAS_ON,
    close_all_open_connectors, coblang_rt_decl_enter, coblang_rt_decl_leave,
    coblang_rt_file_last_linage_counter, coblang_rt_file_last_rec_len,
    coblang_rt_file_last_rel_key, register_fileio_builtin_symbols,
    set_suppress_fatal_exit_for_tests,
};
use coblang_rt_core::fileio_wire::{
    DECL_MASK_EXTEND, DECL_MASK_FILE, DECL_MASK_INPUT, DECL_MASK_IO, DECL_MASK_OUTPUT,
    DynamicAssignStorageKind, FileConnectorWireExt, FileConnectorWireSpec, FileDialectProfile,
    POST_IO_CONTINUE, POST_IO_FATAL_ABORT, POST_IO_FIRE_AT_END, POST_IO_FIRE_AT_EOP,
    POST_IO_FIRE_INVALID_KEY, POST_IO_FIRE_NOT_AT_END, POST_IO_FIRE_NOT_AT_EOP,
    POST_IO_FIRE_NOT_INVALID_KEY, POST_IO_INVOKE_DECL_EXTEND, POST_IO_INVOKE_DECL_FILE,
    POST_IO_INVOKE_DECL_INPUT, POST_IO_INVOKE_DECL_IO, POST_IO_INVOKE_DECL_OUTPUT, WireAltKey,
    WireAssignKind, WireConnectorIdentity, encode_file_connector_spec_with_ext,
};
use coblang_rt_core::with_global_runtime;
use std::fs;
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

/// Shared helper slice `helpers_ext_1`.
mod helpers_ext_1;
use self::helpers_ext_1::*;
/// Shared helper slice `helpers_ext_2`.
mod helpers_ext_2;
use self::helpers_ext_2::*;
/// Shared helper slice `helpers_ext_3`.
mod helpers_ext_3;
use self::helpers_ext_3::*;
/// Child test slice `track10f_dynamic_assign`.
mod track10f_dynamic_assign;

/// Sets or restores restrictive test permissions on `path` across Unix (`chmod`) and Windows (`readonly`).
///
/// # Arguments
///
/// * `path` - Target file or directory path.
/// * `unix_mode` - Octal POSIX permission bits (`0o000`, `0o500`, `0o600`, `0o700`).
fn set_test_path_mode(path: &Path, unix_mode: u32) {
    #[cfg(unix)]
    {
        let _ignored = fs::set_permissions(path, fs::Permissions::from_mode(unix_mode));
    }
    #[cfg(not(unix))]
    {
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_readonly((unix_mode & 0o200) == 0);
            let _ignored = fs::set_permissions(path, perms);
        }
    }
}

/// Acquires [`FILEIO_ABI_LOCK`] and resets runtime file state and environment overrides.
fn lock_clean() -> MutexGuard<'static, ()> {
    let guard = FILEIO_ABI_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    close_all_open_connectors();
    set_suppress_fatal_exit_for_tests(true);
    with_global_runtime(coblang_rt_core::CobolRuntimeContext::tidy);
    guard
}

/// Sets an OS environment variable under [`FILEIO_ABI_LOCK`].
///
/// # Arguments
///
/// * `key` - Environment variable name.
/// * `val` - Override string value.
fn set_rt_env(key: &str, val: &str) {
    set_os_env(key, val);
}

/// Removes an OS environment variable under [`FILEIO_ABI_LOCK`].
///
/// # Arguments
///
/// * `key` - Environment variable name.
fn unset_rt_env(key: &str) {
    unset_os_env(key);
}

/// Creates a unique scratch directory for a test case.
///
/// # Arguments
///
/// * `tag` - Subdirectory suffix.
fn make_test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("coblang_10f_abi_{}_{tag}", std::process::id()));
    let _ignored = fs::remove_dir_all(&dir);
    let _ignored = fs::create_dir_all(&dir);
    dir
}

/// Builds a baseline [`FileConnectorWireSpec`] for `unit_fc` and `org`.
///
/// # Arguments
///
/// * `unit_fc` - `(owner_unit, owner_fc)` identifier.
/// * `name` - Logical COBOL file connector name.
/// * `org` - File organization.
/// * `assign` - `ASSIGN TO` target kind.
/// * `rec_len` - Fixed/max record byte length.
fn base_spec(
    unit_fc: (u32, u32),
    name: &str,
    org: HirFileOrganization,
    assign: WireAssignKind,
    rec_len: u32,
) -> FileConnectorWireSpec {
    FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: unit_fc.0,
            owner_fc: unit_fc.1,
        },
        file_name: String::from(name),
        organization: org,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Required,
        assign,
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: rec_len,
        max_record_bytes: rec_len,
        relative_key_digits: 0,
        lock_mode: HirFileLockMode::Default,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    }
}

/// Serializes `spec` with default [`FileConnectorWireExt`].
///
/// # Arguments
///
/// * `spec` - Connector wire spec.
fn enc_default(spec: &FileConnectorWireSpec) -> Vec<u8> {
    let ext = FileConnectorWireExt {
        primary_apply_collation: true,
        ..FileConnectorWireExt::default()
    };
    encode_file_connector_spec_with_ext(spec, &ext)
}

/// Writes byte `val` at `idx` in `buf`.
///
/// # Arguments
///
/// * `buf` - Mutable byte buffer.
/// * `idx` - Byte offset.
/// * `val` - Byte value.
fn set_u8(buf: &mut [u8], idx: usize, val: u8) {
    if let Some(slot) = buf.get_mut(idx) {
        *slot = val;
    }
}

/// Writes big-endian `u16` `val` at `offset` in `buf`.
///
/// # Arguments
///
/// * `buf` - Mutable byte buffer.
/// * `offset` - Byte offset.
/// * `val` - Unsigned 16-bit value.
fn put_be16(buf: &mut [u8], offset: usize, val: u16) {
    for (d, &s) in buf.iter_mut().skip(offset).zip(val.to_be_bytes().iter()) {
        *d = s;
    }
}

/// Writes big-endian `u32` `val` at `offset` in `buf`.
///
/// # Arguments
///
/// * `buf` - Mutable byte buffer.
/// * `offset` - Byte offset.
/// * `val` - Unsigned 32-bit value.
fn put_be32(buf: &mut [u8], offset: usize, val: u32) {
    for (d, &s) in buf.iter_mut().skip(offset).zip(val.to_be_bytes().iter()) {
        *d = s;
    }
}

/// Writes native-endian 64-bit exposed provenance address `addr` at `offset` in `buf`.
///
/// # Arguments
///
/// * `buf` - Mutable byte buffer.
/// * `offset` - Byte offset.
/// * `addr` - Exposed pointer provenance address.
fn put_ptr64(buf: &mut [u8], offset: usize, addr: usize) {
    for (d, &s) in buf
        .iter_mut()
        .skip(offset)
        .zip((addr as u64).to_ne_bytes().iter())
    {
        *d = s;
    }
}

/// Exercises invalid `RecordByteLen` and `RecordBounds` wire specs.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_invalid_seq_and_bounds_specs() {
    let mut s_min0 = base_spec(
        (9, 1),
        "M0",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(String::from("m0.dat")),
        4,
    );
    s_min0.min_record_bytes = 0;
    assert_eq!(
        file_open(
            Some(&enc_default(&s_min0)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            None,
            0
        ),
        POST_IO_FATAL_ABORT
    );

    let mut s_max0 = base_spec(
        (9, 2),
        "M1",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(String::from("m1.dat")),
        0,
    );
    s_max0.min_record_bytes = 4;
    assert_eq!(
        file_open(
            Some(&enc_default(&s_max0)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            None,
            0
        ),
        POST_IO_FATAL_ABORT
    );

    let mut s_ix_fix = base_spec(
        (9, 3),
        "IXF",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(String::from("ixf.idx")),
        u32::MAX,
    );
    assert_eq!(
        file_open(
            Some(&enc_default(&s_ix_fix)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            None,
            0,
        ),
        POST_IO_FATAL_ABORT
    );

    s_ix_fix.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 9,
        owner_fc: 4,
    };
    s_ix_fix.record_format = HirRecordFormat::Varying;
    s_ix_fix.min_record_bytes = 16;
    s_ix_fix.max_record_bytes = 8;
    assert_eq!(
        file_open(
            Some(&enc_default(&s_ix_fix)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            None,
            0,
        ),
        POST_IO_FATAL_ABORT
    );
}

/// Exercises invalid `KeySegmentSpec` and out-of-bounds `IsamSchema` wire specs.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_invalid_key_specs() {
    let mut s_pk0 = base_spec(
        (9, 5),
        "PK0",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(String::from("pk0.idx")),
        8,
    );
    s_pk0.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 0,
    }];
    assert_eq!(
        file_open(
            Some(&enc_default(&s_pk0)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            None,
            0
        ),
        POST_IO_FATAL_ABORT
    );

    let mut alt_key_zero = base_spec(
        (9, 6),
        "AK0",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(String::from("ak0.idx")),
        8,
    );
    alt_key_zero.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    alt_key_zero.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 0,
        }],
        duplicates: HirDuplicateKeyPolicy::Unique,
        suppression: None,
    }];
    assert_eq!(
        file_open(
            Some(&enc_default(&alt_key_zero)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            None,
            0,
        ),
        POST_IO_FATAL_ABORT
    );

    let mut s_oob = base_spec(
        (9, 7),
        "OOB",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(String::from("oob.idx")),
        4,
    );
    s_oob.primary_key_segments = vec![HirKeySegment {
        offset: 10,
        length: 4,
    }];
    assert_eq!(
        file_open(
            Some(&enc_default(&s_oob)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            None,
            0
        ),
        POST_IO_FATAL_ABORT
    );
}

/// Exercises `LINAGE` counter latches, `write_report_line`, and `AT END-OF-PAGE` branches.
///
/// # Arguments
///
/// * `wire` - Test `&[u8]` wire argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_seq_linage_and_report_writes(wire: &[u8], st: &mut [u8; 2]) {
    assert_eq!(file_set_linage(Some(wire), (4, 9, 0, 0)), 0);
    assert_eq!(file_set_linage(Some(wire), (6, 0, 1, 1)), 0);
    assert_eq!(file_set_linage(Some(wire), (6, 5, 1, 1)), 0);
    write_report_line("FSEQ", b"CLOSED", 2, 1);
    assert_eq!(
        file_open(Some(wire), None, (1, 1), (6, 5, 1, 1), Some(st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(st, b"07");
    assert_eq!(coblang_rt_file_last_linage_counter(), 1);

    write_report_line("MISSING_FD", b"HI", 2, 1);
    write_report_line("FSEQ", b"RPT", 2, 1);
    assert_eq!(
        file_write(
            Some(wire),
            Some(b"LINE01"),
            (1, 1),
            (0, 1, INLINE_FLAG_HAS_NOT_ON),
            Some(st),
            0,
        ),
        POST_IO_FIRE_NOT_AT_EOP
    );
    assert_eq!(
        file_write(
            Some(wire),
            Some(b"LINE02"),
            (1, 3),
            (0, 1, INLINE_FLAG_HAS_ON),
            Some(st),
            0,
        ),
        POST_IO_FIRE_AT_EOP
    );
    let _ignored = file_write(Some(wire), Some(b"LINE03"), (3, 0), (0, 0, 0), Some(st), 0);
    assert_eq!(
        file_write(
            Some(wire),
            Some(b"LINE3B"),
            (1, 1),
            (0, 1, INLINE_FLAG_HAS_ON),
            Some(st),
            0,
        ),
        POST_IO_CONTINUE
    );
    assert_eq!(
        file_write(
            Some(wire),
            Some(b"LINE3C"),
            (1, 5),
            (0, 1, INLINE_FLAG_HAS_NOT_ON),
            Some(st),
            0,
        ),
        POST_IO_CONTINUE
    );
    let _ignored = file_write(Some(wire), Some(b"LINE04"), (4, 0), (0, 0, 0), Some(st), 0);
    let _ignored = file_close(Some(wire), 2, Some(st), 0);
}

/// Exercises `Varying` `Sequential`, `IO_<NAME>` overrides, `COB_SYNC`, and `SHARING` modes.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_seq_varying_sharing_and_sync(dir: &Path) {
    let vpath = dir.join("vseq.dat");
    let mut sp = base_spec(
        (1, 1),
        "FVSEQ",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(vpath.to_string_lossy().into_owned()),
        8,
    );
    sp.identity = WireConnectorIdentity::External(String::from("EXT_FVSEQ"));
    sp.record_format = HirRecordFormat::Varying;
    sp.min_record_bytes = 4;
    sp.lock_mode = HirFileLockMode::Manual;
    sp.sharing_mode = Some(HirFileSharingMode::AllOther);
    set_rt_env("IO_FVSEQ", "format=mf");
    set_rt_env("COB_SYNC", "P");
    let wire = enc_default(&sp);
    let mut st = [0_u8; 2];

    let _ignored = file_open(Some(&wire), None, (1, 4), (4, 0, 0, 0), Some(&mut st), 0);
    write_report_line("FVSEQ", b"AB", 2, 1);
    write_report_line("FVSEQ", b"ABCD", 2, 1);
    write_report_line("FVSEQ", b"ABCDEFGHIJ", 4, 1);
    set_rt_env("COB_SYNC", "S");
    let _ignored = file_write(
        Some(&wire),
        Some(b"ABCD"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_unlock(Some(&wire), Some(&mut st), 0);
    let _ignored = file_close(Some(&wire), 0, Some(&mut st), 0);
    let _ignored = file_unlock(Some(&wire), Some(&mut st), 0);

    let _ignored = file_open(Some(&wire), None, (2, 5), (0, 0, 0, 0), Some(&mut st), 0);
    let mut rbuf = [0_u8; 8];
    assert_eq!(
        file_read(
            Some(&wire),
            Some(&mut rbuf),
            0,
            (1, 0, 0),
            None,
            (0, 0, 0),
            Some(&mut st)
        ),
        POST_IO_CONTINUE
    );
    assert_eq!(&st, b"47");
    let _ignored = file_read(
        Some(&wire),
        None,
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&wire),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&wire), Some(b"WXYZ"), 0, 0, Some(&mut st), 0);
    let _ignored = file_delete(Some(&wire), None, 0, 0, Some(&mut st), 0);
    assert_eq!(&st, b"49");
    let _ignored = file_start(Some(&wire), None, (0, 0, 0), None, 0, (0, 0), Some(&mut st));
    assert_eq!(&st, b"47");
    let _ignored = file_close(Some(&wire), 1, Some(&mut st), 0);
    let _ignored = file_open(Some(&wire), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"38");

    exercise_seq_sharing_modes(dir, &mut st);
    unset_rt_env("IO_FVSEQ");
    unset_rt_env("COB_SYNC");
    close_all_open_connectors();
}

/// Exercises `SHARING WITH READ ONLY` and `SHARING WITH NO OTHER` sequential open modes.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_seq_sharing_modes(dir: &Path, st: &mut [u8; 2]) {
    let mut sp_ro = base_spec(
        (1, 2),
        "FRO",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(dir.join("ro.dat").to_string_lossy().into_owned()),
        4,
    );
    sp_ro.lock_mode = HirFileLockMode::Exclusive;
    sp_ro.sharing_mode = Some(HirFileSharingMode::ReadOnly);
    let w_ro = enc_default(&sp_ro);
    let _ignored = file_open(Some(&w_ro), None, (1, 6), (0, 0, 0, 0), Some(st), 0);
    assert_eq!(st, b"37");
    let _ignored = file_open(Some(&w_ro), None, (0, 6), (0, 0, 0, 0), Some(st), 0);
    assert_eq!(st, b"35");

    let mut spec_no_other = sp_ro;
    spec_no_other.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 1,
        owner_fc: 3,
    };
    spec_no_other.lock_mode = HirFileLockMode::Automatic;
    spec_no_other.sharing_mode = Some(HirFileSharingMode::NoOther);
    let _ignored = file_open(
        Some(&enc_default(&spec_no_other)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(st),
        0,
    );
}

/// Exercises `IO_<NAME>=advancing_line`, raw `NoneRaw` writes, root-path stem lookup, and empty literal `ASSIGN`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_seq_advancing_and_root_stem(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_adv = base_spec(
        (1, 10),
        "FADV",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(dir.join("adv_seq.dat").to_string_lossy().into_owned()),
        4,
    );
    set_rt_env("IO_FADV", "type=sa");
    let w_adv = enc_default(&sp_adv);
    let _ignored = file_open(Some(&w_adv), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_adv),
        Some(b"ADV1"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_adv), 0, Some(&mut st), 0);

    set_rt_env("IO_FADV", "format=mf");
    let _ignored = file_open(Some(&w_adv), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_adv),
        Some(b"RAW1"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_adv), 0, Some(&mut st), 0);
    unset_rt_env("IO_FADV");

    let sp_root = base_spec(
        (1, 11),
        "FROOT",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(String::from("/")),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_root)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );

    let sp_empty = base_spec(
        (1, 12),
        "FEMPLIT",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(String::new()),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_empty)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"31");
    close_all_open_connectors();
}

/// Exercises `DisplayDevice`, `KeyboardDevice`, `STDERR`, `DynamicBuffer`, and `UnsetImplicit`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_assign_devices_and_dynamic(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_disp = base_spec(
        (2, 1),
        "FDISP",
        HirFileOrganization::LineSequential,
        WireAssignKind::DisplayDevice,
        6,
    );
    let w_disp = enc_default(&sp_disp);
    let _ignored = file_open(Some(&w_disp), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"37");
    let _ignored = file_open(Some(&w_disp), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_disp),
        Some(b"OUT!  "),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_disp), 0, Some(&mut st), 0);

    let sp_rel_disp = base_spec(
        (2, 2),
        "FRDISP",
        HirFileOrganization::Relative,
        WireAssignKind::DisplayDevice,
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_rel_disp)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");

    let sp_kbd = base_spec(
        (2, 3),
        "FKBD",
        HirFileOrganization::LineSequential,
        WireAssignKind::KeyboardDevice,
        6,
    );
    let w_kbd = enc_default(&sp_kbd);
    let _ignored = file_open(Some(&w_kbd), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"37");
    let _ignored = file_open(Some(&w_kbd), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut rbuf = [0_u8; 6];
    let _ignored = file_read(
        Some(&w_kbd),
        Some(&mut rbuf),
        0,
        (1, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"47");
    with_stdin_bytes(b"KEYBD\r\n", || {
        let _ignored = file_read(
            Some(&w_kbd),
            Some(&mut rbuf),
            0,
            (0, 0, 0),
            None,
            (0, 0, 0),
            Some(&mut st),
        );
    });
    assert_eq!(&st, b"00");
    assert_eq!(&rbuf, b"KEYBD ");
    let _ignored = file_close(Some(&w_kbd), 0, Some(&mut st), 0);

    let sp_err = base_spec(
        (2, 4),
        "FERR",
        HirFileOrganization::LineSequential,
        WireAssignKind::ExternalEnv(String::from(":CE:")),
        6,
    );
    let w_err = enc_default(&sp_err);
    let _ignored = file_open(Some(&w_err), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_err),
        Some(b"ERR!  "),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_err), 0, Some(&mut st), 0);

    exercise_dynamic_and_implicit_assign(dir);
}

/// Exercises `DynamicBuffer` (`NULL`, empty, spaces, NUL-padded) and `UnsetImplicit` env lookup.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_dynamic_and_implicit_assign(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_dyn = base_spec(
        (2, 5),
        "FDYN",
        HirFileOrganization::LineSequential,
        WireAssignKind::DynamicBuffer,
        4,
    );
    let w_dyn = enc_default(&sp_dyn);
    let _ignored = file_open(Some(&w_dyn), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"31");
    let _ignored = file_open(
        Some(&w_dyn),
        Some(b""),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"31");
    let _ignored = file_open(
        Some(&w_dyn),
        Some(b"   "),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"31");
    let _ignored = file_open(
        Some(&w_dyn),
        Some(b"\0abc"),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"31");

    set_rt_env("COB_FILE_MAPPING", "0");
    set_rt_env("COB_FILE_PATH", &dir.to_string_lossy());
    let _ignored = file_open(
        Some(&w_dyn),
        Some(b"dyn1.txt\0   "),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(&w_dyn), 0, Some(&mut st), 0);
    unset_rt_env("COB_FILE_MAPPING");
    unset_rt_env("COB_FILE_PATH");

    let imp_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::GnuStandard,
        dyn_storage: DynamicAssignStorageKind::UnsetImplicit,
        dyn_var_name: Some(String::from("IMP_VAR-1")),
        primary_apply_collation: true,
        alt_apply_collation: Vec::new(),
        has_source_location: false,
    };
    let mut sp_imp = sp_dyn.clone();
    sp_imp.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 2,
        owner_fc: 6,
    };
    let w_imp = encode_file_connector_spec_with_ext(&sp_imp, &imp_ext);
    set_rt_env("DD_IMP_VAR_1", "   ");
    let _ignored = file_open(Some(&w_imp), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"35");

    let p_imp = dir.join("imp.txt");
    let _ignored = fs::write(&p_imp, b"1234\n");
    set_rt_env("DD_IMP_VAR_1", &p_imp.to_string_lossy());
    let _ignored = file_open(Some(&w_imp), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(&w_imp), 0, Some(&mut st), 0);

    set_rt_env("DD_IMP_VAR_1", "IMP_VAR-1");
    let _ignored = file_open(Some(&w_imp), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    unset_rt_env("DD_IMP_VAR_1");

    let mut sp_imp_none = sp_dyn;
    sp_imp_none.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 2,
        owner_fc: 8,
    };
    let w_imp_none = encode_file_connector_spec_with_ext(
        &sp_imp_none,
        &FileConnectorWireExt {
            dyn_storage: DynamicAssignStorageKind::UnsetImplicit,
            dyn_var_name: None,
            ..imp_ext
        },
    );
    let _ignored = file_open(
        Some(&w_imp_none),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    exercise_cob_file_path_and_env_mapping(dir, &p_imp);
}

/// Exercises `COB_FILE_PATH` directory probing and `DD_<NAME>` environment mapping.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
/// * `p_imp` - Existing sample file path.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_cob_file_path_and_env_mapping(dir: &Path, p_imp: &Path) {
    let mut st = [0_u8; 2];
    let empty_sub = dir.join("empty_sub");
    let _ignored = fs::create_dir_all(&empty_sub);
    set_rt_env(
        "COB_FILE_PATH",
        &format!("{}:{}", empty_sub.display(), dir.display()),
    );
    let sp_probe = base_spec(
        (2, 9),
        "FPRB",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("imp.txt")),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_probe)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(&enc_default(&sp_probe)), 0, Some(&mut st), 0);
    unset_rt_env("COB_FILE_PATH");

    set_rt_env("DD_SAME", "SAME");
    let sp_same = base_spec(
        (2, 10),
        "FSAME",
        HirFileOrganization::LineSequential,
        WireAssignKind::EnvOrLiteral(String::from("SAME")),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_same)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    unset_rt_env("DD_SAME");

    let sp_env = base_spec(
        (2, 7),
        "FENV",
        HirFileOrganization::LineSequential,
        WireAssignKind::EnvOrLiteral(String::from("MYENVF")),
        4,
    );
    set_rt_env("DD_MYENVF", &p_imp.to_string_lossy());
    let _ignored = file_open(
        Some(&enc_default(&sp_env)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(&enc_default(&sp_env)), 0, Some(&mut st), 0);
    unset_rt_env("DD_MYENVF");
}

/// Exercises pipe spawn failures when `PATH` is empty (`""` on Unix) or command exceeds Win32 `CreateProcessW` limit.
///
/// # Arguments
///
/// * `w_dyn` - Test `&[u8]` w dyn argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_pipe_empty_path_faults(w_dyn: &[u8]) {
    #[cfg(not(windows))]
    with_os_env_override("PATH", "", &mut || {
        for (cmd, mode_opt) in [
            (&b"< sh"[..], (0, 0)),
            (&b"> sh"[..], (1, 0)),
            (&b"| sh"[..], (0, 0)),
            (&b"| sh"[..], (2, 0)),
        ] {
            let mut s = [0_u8; 2];
            let _ignored = file_open(
                Some(w_dyn),
                Some(cmd),
                mode_opt,
                (0, 0, 0, 0),
                Some(&mut s),
                0,
            );
            assert_eq!(&s, b"37");
        }
    });
    #[cfg(windows)]
    {
        let overlong = "a".repeat(40_000);
        for (prefix, mode_opt) in [("<", (0, 0)), (">", (1, 0)), ("|", (0, 0)), ("|", (2, 0))] {
            let cmd = format!("{prefix} {overlong}");
            let mut s = [0_u8; 2];
            let _ignored = file_open(
                Some(w_dyn),
                Some(cmd.as_bytes()),
                mode_opt,
                (0, 0, 0, 0),
                Some(&mut s),
                0,
            );
            assert_eq!(&s, b"37");
        }
    }
}
