//! Safe integration test suite exercising Track 10F `coblang_rt::fileio_abi` runtime entrypoints,
//! `EXTFH` (`FCD2`/`FCD3`/`KDB`), `CBL_*_VFILE*`, `COMMIT`/`ROLLBACK`, `COB_TRACE_IO`, pipes,
//! `ASSIGN` resolution, OS `flock` sharing, and post-I/O `DECLARATIVES` dispatch.

use std::fs;
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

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

/// Process-wide mutex serializing tests that mutate thread-local connectors and runtime environment state.
static FILEIO_ABI_LOCK: Mutex<()> = Mutex::new(());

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

/// Exercises null/corrupt wire guards, staging registers, declarative re-entrancy, and status descriptions.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn abi_null_guards_staging_declaratives_and_status_descriptions() {
    let _g = lock_clean();
    register_fileio_builtin_symbols();
    exercise_builtin_thunks();

    assert_eq!(coblang_rt_decl_enter(1, 10), 1);
    assert_eq!(coblang_rt_decl_enter(1, 10), 0);
    assert_eq!(coblang_rt_decl_leave(1, 10), 0);
    assert_eq!(coblang_rt_file_last_rec_len(), -1);
    assert_eq!(coblang_rt_file_last_rel_key(), -1);
    assert_eq!(coblang_rt_file_last_linage_counter(), -1);

    for raw in [
        *b"10", *b"14", *b"21", *b"22", *b"23", *b"24", *b"30", *b"31", *b"34", *b"35", *b"37",
        *b"38", *b"41", *b"42", *b"43", *b"44", *b"46", *b"47", *b"48", *b"49", *b"61", *b"91",
        *b"99",
    ] {
        let code = make_status_code(raw);
        assert_ne!(status_description(code), "");
    }

    let bad_wire = b"BAD!";
    let mut rec = [b'A'; 8];
    let mut st = [0_u8; 2];
    assert_eq!(file_set_linage(None, (0, 0, 0, 0)), 0);
    assert_eq!(file_set_linage(None, (10, 0, 0, 0)), 0);
    assert_eq!(file_set_linage(Some(bad_wire), (10, 0, 0, 0)), 0);

    for wire_opt in [None, Some(bad_wire.as_slice())] {
        assert_eq!(
            file_open(wire_opt, None, (0, 0), (0, 0, 0, 0), None, 0),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(file_close(wire_opt, 0, None, 0), POST_IO_FATAL_ABORT);
        assert_eq!(
            file_read(
                wire_opt,
                Some(&mut rec),
                0,
                (0, 0, 0),
                None,
                (0, 0, 0),
                None
            ),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(
            file_write(wire_opt, Some(&rec), (0, 0), (0, 0, 0), None, 0),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(
            file_rewrite(wire_opt, Some(&rec), 0, 0, None, 0),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(
            file_delete(wire_opt, Some(&rec), 0, 0, None, 0),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(
            file_delete_physical(wire_opt, None, 0, None, 0),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(
            file_start(wire_opt, Some(&rec), (0, 0, 0), None, 0, (0, 0), None),
            POST_IO_FATAL_ABORT
        );
        assert_eq!(file_unlock(wire_opt, None, 0), POST_IO_FATAL_ABORT);
    }
    assert_eq!(
        file_read(
            Some(bad_wire),
            None,
            4,
            (0, 0, 0),
            None,
            (0, 0, 0),
            Some(&mut st),
        ),
        POST_IO_FATAL_ABORT
    );
    assert_eq!(
        file_write(Some(bad_wire), None, (0, 0), (0, 0, 0), None, 0),
        POST_IO_FATAL_ABORT
    );
    assert_eq!(
        file_rewrite(Some(bad_wire), None, 0, 0, None, 0),
        POST_IO_FATAL_ABORT
    );

    exercise_invalid_seq_and_bounds_specs();
    exercise_invalid_key_specs();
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

/// Exercises `Sequential` `LINAGE`, advancing modes, `write_report_line`, `COB_SYNC`, and `LockSharingMode`.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn abi_sequential_linage_advancing_report_and_sync() {
    let _g = lock_clean();
    let dir = make_test_dir("seq");
    let seq_path = dir.join("seq1.dat");
    let mut sp = base_spec(
        (1, 0),
        "FSEQ",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(seq_path.to_string_lossy().into_owned()),
        6,
    );
    sp.optionality = HirFileOptionality::Optional;
    sp.print_mode = HirPrintAdvancingMode::LineAdvancing;
    let wire = enc_default(&sp);
    let mut st = [0_u8; 2];

    assert_eq!(
        file_open(Some(&wire), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(&st, b"05");
    assert_eq!(
        file_open(Some(&wire), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(&st, b"41");
    assert_eq!(
        file_close(Some(&wire), 3, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(
        file_close(Some(&wire), 0, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(
        file_close(Some(&wire), 0, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(&st, b"42");

    assert_eq!(
        file_open(Some(&wire), None, (1, 1), (4, 9, 0, 0), Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(&st, b"30");

    exercise_seq_linage_and_report_writes(&wire, &mut st);
    exercise_seq_varying_sharing_and_sync(&dir);
    exercise_seq_advancing_and_root_stem(&dir);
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

/// Exercises `LineSequential`, `ASSIGN` variants, `UnsetImplicit`, concatenation, and standard streams.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn abi_line_sequential_assign_concat_and_streams() {
    let _g = lock_clean();
    let dir = make_test_dir("ls");
    let ls_path = dir.join("ls.txt");
    let mut sp = base_spec(
        (2, 0),
        "FLS",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(ls_path.to_string_lossy().into_owned()),
        8,
    );
    sp.print_mode = HirPrintAdvancingMode::LineAdvancing;
    let mf_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::MicroFocus,
        primary_apply_collation: true,
        ..FileConnectorWireExt::default()
    };
    let mf_wire = encode_file_connector_spec_with_ext(&sp, &mf_ext);
    let mut st = [0_u8; 2];

    set_rt_env("COB_SYNC", "1");
    assert_eq!(file_set_linage(Some(&mf_wire), (5, 0, 0, 0)), 0);
    let _ignored = file_open(Some(&mf_wire), None, (1, 0), (5, 0, 0, 0), Some(&mut st), 0);
    write_report_line("FLS", b"RPT1", 2, 1);
    write_report_line("FLS", b"RPT2", 2, 2);
    write_report_line("FLS", b"RPT3", 4, 1);
    let _ignored = file_write(
        Some(&mf_wire),
        Some(b"LINEA   "),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_write(
        Some(&mf_wire),
        Some(b"LINEB   "),
        (2, 1),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&mf_wire), 0, Some(&mut st), 0);

    set_rt_env("COB_LS_SPLIT", "0");
    let _ignored = file_open(Some(&mf_wire), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut rbuf = [0_u8; 8];
    assert_eq!(
        file_read(
            Some(&mf_wire),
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
        Some(&mf_wire),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&mf_wire), Some(b"RPTX    "), 0, 0, Some(&mut st), 0);
    let _ignored = file_close(Some(&mf_wire), 0, Some(&mut st), 0);
    unset_rt_env("COB_LS_SPLIT");

    set_rt_env("COB_LS_TRUNCATE", "1");
    let _ignored = file_open(Some(&mf_wire), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    while st != *b"10" {
        let _ignored = file_read(
            Some(&mf_wire),
            Some(&mut rbuf),
            0,
            (0, 0, 0),
            None,
            (0, 0, 0),
            Some(&mut st),
        );
    }
    assert_eq!(&st, b"10");
    let _ignored = file_close(Some(&mf_wire), 0, Some(&mut st), 0);
    unset_rt_env("COB_LS_TRUNCATE");
    unset_rt_env("COB_SYNC");

    exercise_assign_devices_and_dynamic(&dir);
    exercise_concat_and_pipes(&dir);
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

/// Exercises `COB_SEQ_CONCAT_NAME`, `<`/`>`/`|` shell pipes, and `TMPDIR`/`PATH` fault injection.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_concat_and_pipes(dir: &Path) {
    let mut st = [0_u8; 2];
    let p_a = dir.join("ca.txt");
    let p_b = dir.join("cb.txt");
    let _ignored = fs::write(&p_a, b"AAAA\n");
    let _ignored = fs::write(&p_b, b"BBBB\n");
    set_rt_env("COB_SEQ_CONCAT_NAME", "1");

    let cat_ok = format!("{}+{}", p_a.display(), p_b.display());
    let sp_cat = base_spec(
        (3, 0),
        "FCAT",
        HirFileOrganization::LineSequential,
        WireAssignKind::DynamicBuffer,
        4,
    );
    let mut sp_cat_opt = sp_cat.clone();
    sp_cat_opt.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 3,
        owner_fc: 1,
    };
    sp_cat_opt.optionality = HirFileOptionality::Optional;
    let w_cat = enc_default(&sp_cat);
    let w_cat_opt = enc_default(&sp_cat_opt);

    set_rt_env("DD_CATMAP", &cat_ok);
    let sp_cat_env = base_spec(
        (3, 2),
        "FCATE",
        HirFileOrganization::LineSequential,
        WireAssignKind::EnvOrLiteral(String::from("CATMAP")),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_cat_env)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(&enc_default(&sp_cat_env)), 0, Some(&mut st), 0);
    unset_rt_env("DD_CATMAP");

    let miss_cat = format!("{}+{}", p_a.display(), dir.join("missing.txt").display());
    let _ignored = file_open(
        Some(&w_cat),
        Some(miss_cat.as_bytes()),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"35");
    let _ignored = file_open(
        Some(&w_cat_opt),
        Some(miss_cat.as_bytes()),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(&w_cat_opt), 0, Some(&mut st), 0);

    let dir_cat = format!("{}+{}", p_a.display(), dir.display());
    let _ignored = file_open(
        Some(&w_cat),
        Some(dir_cat.as_bytes()),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"30");

    let empty_sub = dir.join("empty_sub");
    let _ignored = fs::create_dir_all(&empty_sub);
    set_rt_env(
        "COB_FILE_PATH",
        &format!("{}:{}", empty_sub.display(), dir.display()),
    );
    let sp_cat_lit = base_spec(
        (3, 12),
        "FCATLIT",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("ca.txt+cb.txt")),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_cat_lit)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(&enc_default(&sp_cat_lit)), 0, Some(&mut st), 0);
    unset_rt_env("COB_FILE_PATH");
    unset_rt_env("COB_SEQ_CONCAT_NAME");

    exercise_shell_pipes(&w_cat);
    exercise_pipe_fault_injection(&w_cat, &cat_ok);
}

/// Exercises `< cmd`, `> cmd`, and `| cmd` shell pipes across `INPUT`, `OUTPUT`, and `I-O`.
///
/// # Arguments
///
/// * `w_dyn` - Dynamic `LineSequential` wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_shell_pipes(w_dyn: &[u8]) {
    let mut st = [0_u8; 2];
    let mut rbuf = [0_u8; 4];

    let sp_rel_p = base_spec(
        (3, 3),
        "FRLP",
        HirFileOrganization::Relative,
        WireAssignKind::Literal(String::from("< echo hi")),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_rel_p)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");

    let _ignored = file_open(
        Some(w_dyn),
        Some(b"< echo HI"),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");
    #[cfg(windows)]
    let in_pipe_cmd: &[u8] = b"< echo P1";
    #[cfg(not(windows))]
    let in_pipe_cmd: &[u8] = b"< printf 'P1\\n'";
    let _ignored = file_open(
        Some(w_dyn),
        Some(in_pipe_cmd),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_read(
        Some(w_dyn),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_close(Some(w_dyn), 0, Some(&mut st), 0);

    #[cfg(windows)]
    let out_pipe_cmd: &[u8] = b"> more >NUL";
    #[cfg(not(windows))]
    let out_pipe_cmd: &[u8] = b"> cat >/dev/null";
    let _ignored = file_open(
        Some(w_dyn),
        Some(out_pipe_cmd),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");
    let _ignored = file_open(
        Some(w_dyn),
        Some(b"> /nonexistent_coblang_dir/cmd"),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");
    let _ignored = file_open(
        Some(w_dyn),
        Some(b">>>   "),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"37");
    let _ignored = file_open(
        Some(w_dyn),
        Some(out_pipe_cmd),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_write(
        Some(w_dyn),
        Some(b"PIPE"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(w_dyn), 0, Some(&mut st), 0);
    exercise_bidirectional_shell_pipes(w_dyn);
}

/// Exercises `| cmd` bidirectional shell pipes across `INPUT`, `OUTPUT`, and `I-O`.
///
/// # Arguments
///
/// * `w_dyn` - Test `&[u8]` w dyn argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_bidirectional_shell_pipes(w_dyn: &[u8]) {
    let mut st = [0_u8; 2];
    let mut rbuf = [0_u8; 4];
    let _ignored = file_open(
        Some(w_dyn),
        Some(b"| echo BIDI"),
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(w_dyn), 0, Some(&mut st), 0);

    #[cfg(windows)]
    let bidi_out_cmd: &[u8] = b"| more >NUL";
    #[cfg(not(windows))]
    let bidi_out_cmd: &[u8] = b"| cat >/dev/null";
    let _ignored = file_open(
        Some(w_dyn),
        Some(bidi_out_cmd),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_close(Some(w_dyn), 0, Some(&mut st), 0);

    #[cfg(windows)]
    let bidi_io_cmd: &[u8] = b"| findstr .";
    #[cfg(not(windows))]
    let bidi_io_cmd: &[u8] = b"| cat";
    let _ignored = file_open(
        Some(w_dyn),
        Some(bidi_io_cmd),
        (2, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"00");
    let _ignored = file_write(
        Some(w_dyn),
        Some(b"BD\r "),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_read(
        Some(w_dyn),
        Some(&mut rbuf),
        0,
        (1, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"47");
    let _ignored = file_read(
        Some(w_dyn),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"00");
    let _ignored = file_read(
        Some(w_dyn),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"10");
    let _ignored = file_write(
        Some(w_dyn),
        Some(b"AFTER"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(w_dyn), 0, Some(&mut st), 0);
}

/// Exercises `TMPDIR` and `PATH` fault-injection error branches for pipe/stream staging.
///
/// # Arguments
///
/// * `w_dyn` - Dynamic `LineSequential` wire spec.
/// * `cat_ok` - Existing `a+b` concatenated path string.
fn exercise_pipe_fault_injection(w_dyn: &[u8], cat_ok: &str) {
    let bad_tmp = "/nonexistent_coblang_tmpdir_xyz";
    with_os_env_override("__COBLANG_TEST_UNSET_ENV", "1", &mut || {});
    with_os_env_override("TMPDIR", bad_tmp, &mut || {
        with_os_env_override("TMP", bad_tmp, &mut || {
            with_os_env_override("TEMP", bad_tmp, &mut || {
                let mut s = [0_u8; 2];
                let _ignored = file_open(
                    Some(w_dyn),
                    Some(b"< exit 0"),
                    (0, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                let _ignored = file_open(
                    Some(w_dyn),
                    Some(b"> exit 0"),
                    (1, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                let _ignored = file_open(
                    Some(w_dyn),
                    Some(b"| exit 0"),
                    (0, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                let _ignored = file_open(
                    Some(w_dyn),
                    Some(b"| exit 0"),
                    (2, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                let sp_d = base_spec(
                    (3, 8),
                    "FD1",
                    HirFileOrganization::LineSequential,
                    WireAssignKind::DisplayDevice,
                    4,
                );
                let _ignored = file_open(
                    Some(&enc_default(&sp_d)),
                    None,
                    (1, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                let sp_k = base_spec(
                    (3, 9),
                    "FK1",
                    HirFileOrganization::LineSequential,
                    WireAssignKind::KeyboardDevice,
                    4,
                );
                let _ignored = file_open(
                    Some(&enc_default(&sp_k)),
                    None,
                    (0, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                set_rt_env("COB_SEQ_CONCAT_NAME", "1");
                let _ignored = file_open(
                    Some(w_dyn),
                    Some(cat_ok.as_bytes()),
                    (0, 0),
                    (0, 0, 0, 0),
                    Some(&mut s),
                    0,
                );
                unset_rt_env("COB_SEQ_CONCAT_NAME");
            });
        });
    });
    exercise_pipe_empty_path_faults(w_dyn);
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

/// Exercises `Relative` and `Indexed` verbs, collations, sparse keys, locks, and disk corruption.
#[test]
fn abi_relative_and_indexed_verbs_collation_locks_and_corruption() {
    let _g = lock_clean();
    let dir = make_test_dir("rel_ix");
    exercise_relative_connector(&dir);
    exercise_indexed_connector(&dir);
    exercise_indexed_seq_and_corruption(&dir);
    exercise_indexed_permissions_and_flock(&dir);
}

/// Exercises `Relative` sequential, random, and dynamic operations across all `START` and lock modes.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_relative_connector(dir: &Path) {
    let rpath = dir.join("rel.dat");
    let mut sp_seq = base_spec(
        (4, 0),
        "FREL_S",
        HirFileOrganization::Relative,
        WireAssignKind::Literal(rpath.to_string_lossy().into_owned()),
        4,
    );
    sp_seq.relative_key_digits = 4;
    let w_seq = enc_default(&sp_seq);
    let mut st = [0_u8; 2];

    set_rt_env("COB_SYNC", "1");
    let _ignored = file_open(Some(&w_seq), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"R001"),
        (0, 0),
        (0, 2, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(coblang_rt_file_last_rel_key(), 1);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"R002"),
        (0, 0),
        (0, 2, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);

    let _ignored = file_open(Some(&w_seq), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut rbuf = [0_u8; 4];
    let _ignored = file_read(
        Some(&w_seq),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&w_seq), Some(b"R01U"), 0, 0, Some(&mut st), 0);
    let _ignored = file_delete(Some(&w_seq), Some(&rbuf), 0, 0, Some(&mut st), 0);
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);

    let _ignored = file_open(Some(&w_seq), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"FAIL"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"48");
    for _ in 0..3 {
        let _ignored = file_read(
            Some(&w_seq),
            Some(&mut rbuf),
            0,
            (0, 0, 0),
            None,
            (0, 0, 0),
            Some(&mut st),
        );
    }
    assert_eq!(&st, b"10");
    let _ignored = file_read(
        Some(&w_seq),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"46");
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);
    exercise_relative_dynamic_and_random(sp_seq);
    unset_rt_env("COB_SYNC");
}

/// Exercises `Dynamic` and `Random` `Relative` connector `START`, `READ`, `REWRITE`, and `DELETE` paths.
///
/// # Arguments
///
/// * `sp_seq` - Test `FileConnectorWireSpec` sp seq argument.
fn exercise_relative_dynamic_and_random(sp_seq: FileConnectorWireSpec) {
    let mut st = [0_u8; 2];
    let mut rbuf = [0_u8; 4];
    let mut sp_dyn = sp_seq;
    sp_dyn.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 4,
        owner_fc: 1,
    };
    sp_dyn.access_mode = HirFileAccessMode::Dynamic;
    let w_dyn = enc_default(&sp_dyn);
    let _ignored = file_open(Some(&w_dyn), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_dyn),
        Some(b"R003"),
        (0, 0),
        (3, 2, 0),
        Some(&mut st),
        0,
    );
    for sk in 0..=6 {
        let _ignored = file_start(
            Some(&w_dyn),
            Some(&rbuf),
            (sk, 0, 2),
            None,
            0,
            (0, 0),
            Some(&mut st),
        );
    }
    for lk in 0..=4 {
        let _ignored = file_read(
            Some(&w_dyn),
            Some(&mut rbuf),
            0,
            (2, 0, 2),
            None,
            (lk, 0, 0),
            Some(&mut st),
        );
    }
    let _ignored = file_read(
        Some(&w_dyn),
        Some(&mut rbuf),
        0,
        (1, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&w_dyn), Some(b"R02U"), 2, 0, Some(&mut st), 0);
    let _ignored = file_unlock(Some(&w_dyn), Some(&mut st), 0);
    let _ignored = file_delete(Some(&w_dyn), Some(&rbuf), 3, 0, Some(&mut st), 0);
    let _ignored = file_close(Some(&w_dyn), 0, Some(&mut st), 0);

    let mut sp_rnd = sp_dyn;
    sp_rnd.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 4,
        owner_fc: 2,
    };
    sp_rnd.access_mode = HirFileAccessMode::Random;
    let _ignored = file_open(
        Some(&enc_default(&sp_rnd)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&enc_default(&sp_rnd)), 0, Some(&mut st), 0);
}

/// Exercises `Indexed` sequential/random/dynamic verbs, custom collation, and sparse `SUPPRESS WHEN`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_indexed_connector(dir: &Path) {
    let ipath = dir.join("isam1.idx");
    let mut ranks = [0_u8; 256];
    for (i, slot) in ranks.iter_mut().enumerate() {
        *slot = u8::try_from(255 - i).unwrap_or(0);
    }
    let mut sp = base_spec(
        (5, 0),
        "FIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(ipath.to_string_lossy().into_owned()),
        12,
    );
    sp.access_mode = HirFileAccessMode::Dynamic;
    sp.collating_ranks = Some(ranks);
    sp.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    sp.alternate_keys = vec![
        WireAltKey {
            segments: vec![HirKeySegment {
                offset: 4,
                length: 4,
            }],
            duplicates: HirDuplicateKeyPolicy::WithDuplicates,
            suppression: Some(HirAltKeySuppression::WhenAllByte(b' ')),
        },
        WireAltKey {
            segments: vec![
                HirKeySegment {
                    offset: 8,
                    length: 2,
                },
                HirKeySegment {
                    offset: 10,
                    length: 2,
                },
            ],
            duplicates: HirDuplicateKeyPolicy::Unique,
            suppression: Some(HirAltKeySuppression::WhenExactBytes(b"XXXX".to_vec())),
        },
    ];
    let iso_ext = FileConnectorWireExt {
        dialect: FileDialectProfile::IsoStandard,
        primary_apply_collation: true,
        alt_apply_collation: vec![false, true],
        ..FileConnectorWireExt::default()
    };
    let w_ix = encode_file_connector_spec_with_ext(&sp, &iso_ext);
    let mut st = [0_u8; 2];

    set_rt_env("IX_OPTIONS", "keycheck=0");
    set_rt_env("COB_SYNC", "1");
    let _ignored = file_open(Some(&w_ix), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_ix),
        Some(b"K001A001XXXX"),
        (0, 0),
        (0, 2, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_write(
        Some(&w_ix),
        Some(b"K002    B002"),
        (0, 0),
        (0, 2, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_ix), 3, Some(&mut st), 0);
    assert_eq!(&st, b"07");
    let _ignored = file_close(Some(&w_ix), 2, Some(&mut st), 0);
    assert_eq!(&st, b"07");

    exercise_indexed_reads_starts_and_updates(&w_ix);
    unset_rt_env("IX_OPTIONS");
    unset_rt_env("COB_SYNC");
    exercise_indexed_keyspec_and_empty_start(dir);
}

/// Exercises `Indexed` random/sequential `READ`, `START`, `REWRITE`, and `DELETE` on an openable wire spec.
///
/// # Arguments
///
/// * `w_ix` - Encoded `Indexed` connector wire spec.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_indexed_reads_starts_and_updates(w_ix: &[u8]) {
    let mut st = [0_u8; 2];
    let _ignored = file_open(Some(w_ix), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut rbuf = *b"K001        ";
    let _ignored = file_read(
        Some(w_ix),
        Some(&mut rbuf),
        0,
        (2, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(w_ix),
        Some(&mut rbuf),
        0,
        (2, 0, 0),
        Some(b""),
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(
        file_read(
            Some(w_ix),
            Some(&mut rbuf),
            0,
            (2, 0, 0),
            Some(b"K002"),
            (0, INLINE_FLAG_HAS_ON | INLINE_FLAG_HAS_NOT_ON, 0),
            Some(&mut st),
        ),
        POST_IO_FIRE_NOT_INVALID_KEY
    );
    assert_eq!(
        file_read(
            Some(w_ix),
            Some(&mut rbuf),
            0,
            (2, 0, 0),
            Some(b"NOPE"),
            (0, INLINE_FLAG_HAS_ON | INLINE_FLAG_HAS_NOT_ON, 0),
            Some(&mut st),
        ),
        POST_IO_FIRE_INVALID_KEY
    );
    let _ignored = file_read(
        Some(w_ix),
        Some(&mut rbuf),
        0,
        (2, 99, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(w_ix),
        Some(&mut rbuf),
        0,
        (2, 10, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    assert_eq!(&st, b"23");
    let _ignored = file_read(
        Some(w_ix),
        Some(&mut rbuf),
        0,
        (2, 2, 0),
        Some(b"B002"),
        (0, 0, 0),
        Some(&mut st),
    );
    exercise_indexed_starts_and_mutations(w_ix, &mut rbuf, &mut st);
}

/// Exercises `Indexed` `START` relations, `READ NEXT`/`PREVIOUS`, `REWRITE`, and `DELETE`.
///
/// # Arguments
///
/// * `w_ix` - Test `&[u8]` w ix argument.
/// * `rbuf` - Test `&mut [u8; 12]` rbuf argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_indexed_starts_and_mutations(w_ix: &[u8], rbuf: &mut [u8; 12], st: &mut [u8; 2]) {
    for sk in 0..=6 {
        let _ignored = file_start(
            Some(w_ix),
            Some(rbuf),
            (sk, 0, 0),
            None,
            0,
            (0, 0),
            Some(st),
        );
    }
    let _ignored = file_start(
        Some(w_ix),
        Some(rbuf),
        (0, 0, 0),
        Some(b""),
        0,
        (0, 0),
        Some(st),
    );
    let _ignored = file_start(
        Some(w_ix),
        Some(rbuf),
        (1, 0, 0),
        Some(b"\x00\x00\x00\x00"),
        4,
        (0, 0),
        Some(st),
    );
    assert_eq!(st, b"23");
    let _ignored = file_start(
        Some(w_ix),
        Some(rbuf),
        (2, 0, 0),
        Some(b"K0"),
        2,
        (0, 0),
        Some(st),
    );
    let _ignored = file_start(
        Some(w_ix),
        Some(rbuf),
        (0, 10, 0),
        None,
        0,
        (0, 0),
        Some(st),
    );
    assert_eq!(st, b"23");
    let _ignored = file_start(
        Some(w_ix),
        Some(rbuf),
        (0, 0, 0),
        Some(&[b'K'; 99]),
        99,
        (0, 0),
        Some(st),
    );
    assert_eq!(st, b"23");
    let _ignored = file_read(
        Some(w_ix),
        Some(rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_read(
        Some(w_ix),
        Some(rbuf),
        0,
        (1, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    rbuf.copy_from_slice(b"K002    B02U");
    let _ignored = file_rewrite(Some(w_ix), Some(rbuf), 0, 0, Some(st), 0);
    let _ignored = file_delete(Some(w_ix), Some(rbuf), 0, 0, Some(st), 0);
    let _ignored = file_close(Some(w_ix), 0, Some(st), 0);
}

/// Exercises `KeySpec::try_new` >16-segment error arms, empty `START FIRST`, ascending collation `START LAST`, and directory ISAM `OPEN`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_indexed_keyspec_and_empty_start(dir: &Path) {
    let mut st = [0_u8; 2];
    let mut sp_bad_pk = base_spec(
        (5, 30),
        "FBADPK",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("badpk.idx").to_string_lossy().into_owned()),
        32,
    );
    sp_bad_pk.primary_key_segments = vec![
        HirKeySegment {
            offset: 0,
            length: 1,
        };
        20
    ];
    assert_eq!(
        file_open(
            Some(&enc_default(&sp_bad_pk)),
            None,
            (1, 0),
            (0, 0, 0, 0),
            Some(&mut st),
            0
        ),
        POST_IO_FATAL_ABORT
    );

    let mut sp_bad_alt = base_spec(
        (5, 31),
        "FBADAK",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("badak.idx").to_string_lossy().into_owned()),
        32,
    );
    sp_bad_alt.alternate_keys = vec![WireAltKey {
        segments: vec![
            HirKeySegment {
                offset: 0,
                length: 1,
            };
            20
        ],
        duplicates: HirDuplicateKeyPolicy::Unique,
        suppression: None,
    }];
    assert_eq!(
        file_open(
            Some(&enc_default(&sp_bad_alt)),
            None,
            (1, 0),
            (0, 0, 0, 0),
            Some(&mut st),
            0,
        ),
        POST_IO_FATAL_ABORT
    );
    exercise_indexed_empty_start_and_dir_open(dir, &mut st);
}

/// Exercises empty `START FIRST`/`LAST` under ascending collation and directory ISAM `OPEN` error `"30"`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_indexed_empty_start_and_dir_open(dir: &Path, st: &mut [u8; 2]) {
    let mut asc_ranks = [0_u8; 256];
    for (i, slot) in asc_ranks.iter_mut().enumerate() {
        *slot = u8::try_from(i).unwrap_or(0);
    }
    let mut sp_emp = base_spec(
        (5, 32),
        "FEMPIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("emp_ix.idx").to_string_lossy().into_owned()),
        8,
    );
    sp_emp.collating_ranks = Some(asc_ranks);
    let w_emp = enc_default(&sp_emp);
    let _ignored = file_open(Some(&w_emp), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_close(Some(&w_emp), 0, Some(st), 0);
    let _ignored = file_open(Some(&w_emp), None, (0, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_start(
        Some(&w_emp),
        Some(b"        "),
        (5, 0, 0),
        None,
        0,
        (0, 0),
        Some(st),
    );
    assert_eq!(st, b"23");
    let _ignored = file_start(
        Some(&w_emp),
        Some(b"        "),
        (6, 0, 0),
        None,
        0,
        (0, 0),
        Some(st),
    );
    assert_eq!(st, b"23");
    let _ignored = file_close(Some(&w_emp), 0, Some(st), 0);

    let sp_dir_ix = base_spec(
        (5, 33),
        "FDIRIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.to_string_lossy().into_owned()),
        8,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_dir_ix)),
        None,
        (1, 4),
        (0, 0, 0, 0),
        Some(st),
        0,
    );
    assert_eq!(st, b"30");
}

/// Exercises `Indexed` sequential delete, uncollated `START FIRST`/`LAST`, and on-disk corruption errors.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_indexed_seq_and_corruption(dir: &Path) {
    let mut st = [0_u8; 2];
    let ipath = dir.join("isam_seq.idx");
    let mut sp = base_spec(
        (5, 2),
        "FIXS",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(ipath.to_string_lossy().into_owned()),
        8,
    );
    sp.optionality = HirFileOptionality::Optional;
    let uncol_ext = FileConnectorWireExt {
        primary_apply_collation: false,
        ..FileConnectorWireExt::default()
    };
    let w_seq = encode_file_connector_spec_with_ext(&sp, &uncol_ext);

    let _ignored = file_open(Some(&w_seq), None, (3, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"1KEYDATA"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);

    let _ignored = file_open(Some(&w_seq), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut sp_dup = sp.clone();
    sp_dup.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 5,
        owner_fc: 3,
    };
    sp_dup.lock_mode = HirFileLockMode::Exclusive;
    let _ignored = file_open(
        Some(&enc_default(&sp_dup)),
        None,
        (2, 3),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"61");

    let mut rbuf = [0_u8; 8];
    let _ignored = file_start(
        Some(&w_seq),
        Some(&rbuf),
        (5, 0, 0),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_start(
        Some(&w_seq),
        Some(&rbuf),
        (6, 0, 0),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&w_seq),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_delete(Some(&w_seq), Some(&rbuf), 0, 0, Some(&mut st), 0);
    let _ignored = file_start(
        Some(&w_seq),
        Some(&rbuf),
        (5, 0, 0),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);
    exercise_indexed_disk_corruption(dir, &ipath, sp);
}

/// Exercises on-disk ISAM corruption errors across `READ`, `WRITE`, `REWRITE`, `DELETE`, `START`, and `OPEN`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `ipath` - Test `&Path` ipath argument.
/// * `sp_dyn` - Test `FileConnectorWireSpec` sp dyn argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_indexed_disk_corruption(dir: &Path, ipath: &Path, mut sp_dyn: FileConnectorWireSpec) {
    let mut st = [0_u8; 2];
    let mut rbuf = [0_u8; 8];
    sp_dyn.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 5,
        owner_fc: 4,
    };
    sp_dyn.access_mode = HirFileAccessMode::Dynamic;
    let w_dyn = enc_default(&sp_dyn);
    let _ignored = file_open(Some(&w_dyn), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_dyn),
        Some(b"2KEYDATA"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = fs::write(ipath, b"CORRUPT");
    let _ignored = file_read(
        Some(&w_dyn),
        Some(&mut rbuf),
        0,
        (2, 0, 0),
        Some(b"2"),
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&w_dyn),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_write(
        Some(&w_dyn),
        Some(b"3KEYDATA"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_rewrite(Some(&w_dyn), Some(b"2KEYUPD!"), 0, 0, Some(&mut st), 0);
    let _ignored = file_delete(Some(&w_dyn), Some(b"2KEYUPD!"), 0, 0, Some(&mut st), 0);
    let _ignored = file_start(
        Some(&w_dyn),
        Some(&rbuf),
        (5, 0, 0),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_start(
        Some(&w_dyn),
        Some(&rbuf),
        (0, 0, 0),
        Some(b"2"),
        1,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_close(Some(&w_dyn), 1, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_dyn), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);

    let mut sp_cor = base_spec(
        (5, 5),
        "FCOR",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(ipath.to_string_lossy().into_owned()),
        8,
    );
    sp_cor.access_mode = HirFileAccessMode::Random;
    let _ignored = file_open(
        Some(&enc_default(&sp_cor)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"30");
    let sp_dir_ix = base_spec(
        (5, 15),
        "FDIRIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.to_string_lossy().into_owned()),
        8,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_dir_ix)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"30");
}

/// Exercises missing parent directory (`"35"`), OS `0o000` permission errors, and external `flock` (`"61"`).
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_indexed_permissions_and_flock(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_nf = base_spec(
        (5, 6),
        "FNFD",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("no_sub/f.idx").to_string_lossy().into_owned()),
        8,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_nf)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"35");

    let sp_miss_req = base_spec(
        (5, 11),
        "FMREQ",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("missing_req.idx").to_string_lossy().into_owned()),
        8,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_miss_req)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"35");

    let p_excl = dir.join("excl_new.idx");
    let mut sp_ex1 = base_spec(
        (5, 12),
        "FEX1",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(p_excl.to_string_lossy().into_owned()),
        8,
    );
    sp_ex1.lock_mode = HirFileLockMode::Exclusive;
    let w_ex1 = enc_default(&sp_ex1);
    let _ignored = file_open(Some(&w_ex1), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    assert_eq!(&st, b"00");
    let _ignored = fs::remove_file(&p_excl);
    let mut sp_ex2 = sp_ex1;
    sp_ex2.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 5,
        owner_fc: 13,
    };
    let _ignored = file_open(
        Some(&enc_default(&sp_ex2)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(&st, b"61");
    let _ignored = file_close(Some(&w_ex1), 0, Some(&mut st), 0);

    let ro_dir = dir.join("ro_isam_dir");
    let _ignored = fs::create_dir_all(&ro_dir);
    set_test_path_mode(&ro_dir, 0o500);
    let sp_ro_ix = base_spec(
        (5, 14),
        "FROIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(ro_dir.join("new.idx").to_string_lossy().into_owned()),
        8,
    );
    let w_ro_ix = enc_default(&sp_ro_ix);
    let _ignored = file_open(Some(&w_ro_ix), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_ro_ix), 0, Some(&mut st), 0);
    set_test_path_mode(&ro_dir, 0o700);
    exercise_os_perm_and_advisory_flock(dir);
}

/// Exercises OS `0o000` file permissions and external advisory `flock` contention (`"61"`).
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_os_perm_and_advisory_flock(dir: &Path) {
    let mut st = [0_u8; 2];
    let p_perm = dir.join("noperm.idx");
    let _ignored = fs::write(&p_perm, b"x");
    set_test_path_mode(&p_perm, 0o000);
    let sp_pm = base_spec(
        (5, 7),
        "FPRM",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(p_perm.to_string_lossy().into_owned()),
        8,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_pm)),
        None,
        (0, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_pm)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let sp_seq_pm = base_spec(
        (5, 8),
        "FSPRM",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_perm.to_string_lossy().into_owned()),
        4,
    );
    #[cfg(not(windows))]
    {
        let _ignored = file_open(
            Some(&enc_default(&sp_seq_pm)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(&st, b"37");
    }
    set_test_path_mode(&p_perm, 0o600);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        let excl_res = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&p_perm);
        assert!(excl_res.is_ok());
        let _ignored = file_open(
            Some(&enc_default(&sp_seq_pm)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(&st, b"37");
        let _ignored = file_open(
            Some(&enc_default(&sp_pm)),
            None,
            (0, 0),
            (0, 0, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(&st, b"37");
        drop(excl_res);
    }

    let p_flk = dir.join("flock.dat");
    let _ignored = fs::write(&p_flk, b"1234");
    let sp_flk = base_spec(
        (5, 9),
        "FFLK",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_flk.to_string_lossy().into_owned()),
        4,
    );
    if let Some(held) = acquire_flock_for_test(&p_flk, true) {
        let _ignored = file_open(
            Some(&enc_default(&sp_flk)),
            None,
            (0, 3),
            (0, 0, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(&st, b"61");
        let _ignored = file_delete_physical(Some(&enc_default(&sp_flk)), None, 0, Some(&mut st), 0);
        assert_eq!(&st, b"61");
        release_flock_for_test(held);
    }
}

/// Exercises `DELETE FILE`, post-I/O `DECLARATIVES`, fatal abort (`fork`), `COMMIT`/`ROLLBACK`, and `COB_TRACE_IO`.
#[test]
fn abi_delete_physical_post_io_declaratives_fatal_tx_and_trace() {
    let _g = lock_clean();
    let dir = make_test_dir("post_tx");
    exercise_delete_physical_dialects(&dir);
    exercise_post_io_declaratives_and_clauses(&dir);
    exercise_implicit_close_and_fatal(&dir);
    exercise_transactions_and_trace(&dir);
}

#[cfg(windows)]
/// Isolated child-process worker exercising `coblang_rt_file_fatal_abort` with `suppress = false` on Windows.
#[test]
#[ignore = "invoked via --ignored subprocess by run_forked_fatal_abort on Windows"]
fn isolated_windows_fatal_abort_worker() {
    set_suppress_fatal_exit_for_tests(false);
    let _ignored = file_fatal_abort(None);
}

/// Exercises `DELETE FILE` across `GnuCOBOL`, Micro Focus, and ISO dialects, plus directory/pipe/dynamic paths.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_delete_physical_dialects(dir: &Path) {
    let mut st = [0_u8; 2];
    let p_del = dir.join("del1.dat");
    let _ignored = fs::write(&p_del, b"ABCD");
    let sp = base_spec(
        (6, 0),
        "FDEL",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_del.to_string_lossy().into_owned()),
        4,
    );
    let w_gnu = enc_default(&sp);

    let _ignored = file_open(Some(&w_gnu), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_delete_physical(Some(&w_gnu), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"41");

    let mut sp2 = sp.clone();
    sp2.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 6,
        owner_fc: 1,
    };
    let _ignored = file_delete_physical(Some(&enc_default(&sp2)), None, 0, Some(&mut st), 0);
    let _ignored = file_close(Some(&w_gnu), 0, Some(&mut st), 0);

    assert_eq!(
        file_delete_physical(
            Some(&w_gnu),
            None,
            INLINE_FLAG_HAS_ON | INLINE_FLAG_HAS_NOT_ON,
            Some(&mut st),
            0,
        ),
        POST_IO_FIRE_NOT_INVALID_KEY
    );
    let _ignored = fs::write(&p_del, b"ABCD");
    assert_eq!(
        file_delete_physical(Some(&w_gnu), None, INLINE_FLAG_HAS_ON, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(
        file_delete_physical(Some(&w_gnu), None, INLINE_FLAG_HAS_ON, Some(&mut st), 0),
        POST_IO_FIRE_INVALID_KEY
    );
    assert_eq!(
        file_delete_physical(Some(&w_gnu), None, 0, None, 0),
        POST_IO_CONTINUE
    );

    let mut sp_mf = sp;
    sp_mf.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 6,
        owner_fc: 2,
    };
    let w_mf = encode_file_connector_spec_with_ext(
        &sp_mf,
        &FileConnectorWireExt {
            dialect: FileDialectProfile::MicroFocus,
            ..FileConnectorWireExt::default()
        },
    );
    assert_eq!(
        file_delete_physical(Some(&w_mf), None, 0, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(st, [b'9', 13]);

    let sp_dir = base_spec(
        (6, 4),
        "FDIR",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(dir.to_string_lossy().into_owned()),
        4,
    );
    let _ignored = file_delete_physical(Some(&enc_default(&sp_dir)), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"37");

    let sp_pipe = base_spec(
        (6, 5),
        "FDPIPE",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("< echo x")),
        4,
    );
    let _ignored = file_delete_physical(Some(&enc_default(&sp_pipe)), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"37");
    let sp_out_cmd = base_spec(
        (6, 7),
        "FDWPIPE",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(String::from("> true")),
        4,
    );
    let _ignored = file_delete_physical(Some(&enc_default(&sp_out_cmd)), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"37");

    let sp_dyn = base_spec(
        (6, 6),
        "FDDYN",
        HirFileOrganization::LineSequential,
        WireAssignKind::DynamicBuffer,
        4,
    );
    let w_dd = enc_default(&sp_dyn);
    let _ignored = file_delete_physical(Some(&w_dd), None, 0, Some(&mut st), 0);
    let _ignored = file_delete_physical(Some(&w_dd), Some(b""), 0, Some(&mut st), 0);
    let _ignored = file_delete_physical(Some(&w_dd), Some(b"nope.txt"), 0, Some(&mut st), 0);
}

/// Exercises `ISO` `DELETE FILE`, `SORT USING` (`opt_code = 7`), all 5 `DECL_MASK_*` arms, and `AT END`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_post_io_declaratives_and_clauses(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_iso = base_spec(
        (6, 3),
        "FISO",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(dir.join("iso_miss.dat").to_string_lossy().into_owned()),
        4,
    );
    let w_iso = encode_file_connector_spec_with_ext(
        &sp_iso,
        &FileConnectorWireExt {
            dialect: FileDialectProfile::IsoStandard,
            ..FileConnectorWireExt::default()
        },
    );
    assert_eq!(
        file_delete_physical(Some(&w_iso), None, 0, None, DECL_MASK_FILE),
        POST_IO_INVOKE_DECL_FILE
    );
    assert_eq!(
        file_delete_physical(Some(&w_iso), None, 0, Some(&mut st), 0),
        POST_IO_CONTINUE
    );
    assert_eq!(
        file_delete_physical(Some(&w_iso), None, 0, None, 0),
        POST_IO_FATAL_ABORT
    );

    let mut sp_iso_opt = sp_iso;
    sp_iso_opt.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 6,
        owner_fc: 21,
    };
    sp_iso_opt.optionality = HirFileOptionality::Optional;
    let w_iso_opt = encode_file_connector_spec_with_ext(
        &sp_iso_opt,
        &FileConnectorWireExt {
            dialect: FileDialectProfile::IsoStandard,
            ..FileConnectorWireExt::default()
        },
    );
    let _ignored = file_delete_physical(Some(&w_iso_opt), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"05");

    assert_eq!(
        file_open(Some(&w_iso), None, (0, 7), (0, 0, 0, 0), None, 0),
        POST_IO_FIRE_AT_END
    );
    assert_eq!(
        file_open(
            Some(&w_iso),
            None,
            (0, 7),
            (0, 0, 0, 0),
            None,
            DECL_MASK_INPUT
        ),
        POST_IO_INVOKE_DECL_INPUT
    );
    for (mcode, dmask, expected) in [
        (0, DECL_MASK_INPUT, POST_IO_INVOKE_DECL_INPUT),
        (1, DECL_MASK_OUTPUT, POST_IO_INVOKE_DECL_OUTPUT),
        (2, DECL_MASK_IO, POST_IO_INVOKE_DECL_IO),
        (3, DECL_MASK_EXTEND, POST_IO_INVOKE_DECL_EXTEND),
    ] {
        let sp_m = base_spec(
            (6, 10 + u32::try_from(mcode).unwrap_or(0)),
            "FM",
            HirFileOrganization::Sequential,
            WireAssignKind::Literal(dir.join("no_dir/x.dat").to_string_lossy().into_owned()),
            4,
        );
        assert_eq!(
            file_open(
                Some(&enc_default(&sp_m)),
                None,
                (mcode, 0),
                (0, 0, 0, 0),
                None,
                dmask,
            ),
            expected
        );
    }
    exercise_post_io_at_end_and_lock_delete(dir);
}

/// Exercises `SORT USING` (`opt_code = 7`), `AT END` / `NOT AT END`, and `CLOSE WITH LOCK` before `DELETE FILE`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_post_io_at_end_and_lock_delete(dir: &Path) {
    let mut st = [0_u8; 2];
    let p_at = dir.join("atend.dat");
    let _ignored = fs::write(&p_at, b"1234");
    let sp_at = base_spec(
        (6, 20),
        "FAT",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_at.to_string_lossy().into_owned()),
        4,
    );
    let w_at = enc_default(&sp_at);
    let _ignored = file_open(Some(&w_at), None, (0, 7), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_at), 0, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_at), None, (0, 0), (0, 0, 0, 0), None, 0);
    let mut rbuf = [0_u8; 4];
    assert_eq!(
        file_read(
            Some(&w_at),
            Some(&mut rbuf),
            0,
            (0, 0, 0),
            None,
            (0, INLINE_FLAG_HAS_NOT_ON, 0),
            None,
        ),
        POST_IO_FIRE_NOT_AT_END
    );
    assert_eq!(
        file_read(
            Some(&w_at),
            Some(&mut rbuf),
            0,
            (0, 0, 0),
            None,
            (0, INLINE_FLAG_HAS_ON, 0),
            None,
        ),
        POST_IO_FIRE_AT_END
    );
    let _ignored = file_close(Some(&w_at), 1, Some(&mut st), 0);
    let _ignored = file_delete_physical(Some(&w_at), None, 0, Some(&mut st), 0);
    assert_eq!(&st, b"38");
}

/// Exercises `implicit_close_warning`, `file_fatal_abort` (armed/unarmed), and `run_forked_fatal_abort`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_implicit_close_and_fatal(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_lit = base_spec(
        (0, 0),
        "FLIT",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(dir.join("imp_lit.txt").to_string_lossy().into_owned()),
        4,
    );
    let w_lit = encode_file_connector_spec_with_ext(
        &sp_lit,
        &FileConnectorWireExt {
            has_source_location: true,
            primary_apply_collation: true,
            ..FileConnectorWireExt::default()
        },
    );
    let _ignored = file_open(Some(&w_lit), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);

    let sp_dyn = base_spec(
        (0, 1),
        "FDYN_IMP",
        HirFileOrganization::LineSequential,
        WireAssignKind::DynamicBuffer,
        4,
    );
    let p_d = dir.join("imp_dyn.txt");
    let _ignored = file_open(
        Some(&enc_default(&sp_dyn)),
        Some(p_d.to_string_lossy().as_bytes()),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let sp_disp = base_spec(
        (0, 2),
        "FDSP_IMP",
        HirFileOrganization::LineSequential,
        WireAssignKind::DisplayDevice,
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_disp)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert!(!implicit_close_warning("prog.cob:12"));
    let _ignored = file_open(
        Some(&enc_default(&sp_dyn)),
        Some(b":CE:"),
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    assert!(!implicit_close_warning(""));

    let _ignored = file_open(Some(&w_lit), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_lit), 0, Some(&mut st), 0);
    enter_module_and_arm_io_site("MOD1", "prog.cob", "MAIN;42", "OPEN");
    exercise_internal_fallbacks("U:0:0");
    assert_eq!(file_fatal_abort(Some(&w_lit)), 1);
    leave_module_and_clear_io_site();

    let _ignored = file_close(Some(&w_lit), 0, Some(&mut st), 0);
    exercise_internal_fallbacks("U:0:0");
    enter_module_and_arm_io_site("MOD1", "prog.cob", "MAIN;42", "");
    assert_eq!(file_fatal_abort(None), 1);
    leave_module_and_clear_io_site();

    for (src, loc) in [
        ("prog.cob", "MAIN;0"),
        ("prog.cob", "MAIN;bad"),
        ("", "MAIN;10"),
    ] {
        let _ignored = file_close(Some(&w_lit), 0, Some(&mut st), 0);
        exercise_internal_fallbacks("U:0:0");
        enter_module_and_arm_io_site("MOD1", src, loc, "READ");
        assert_eq!(file_fatal_abort(None), 1);
        leave_module_and_clear_io_site();
    }
    exercise_internal_fallbacks("");
    assert_eq!(file_fatal_abort(None), 1);
    assert_eq!(file_fatal_abort(None), 1);
    assert_ne!(run_forked_fatal_abort(&w_lit), 0);
    set_suppress_fatal_exit_for_tests(true);
}

/// Exercises `COMMIT`/`ROLLBACK` across all 4 organizations and `COB_TRACE_IO` across all verbs.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_transactions_and_trace(dir: &Path) {
    let mut st = [0_u8; 2];
    for (idx, org) in [
        HirFileOrganization::Sequential,
        HirFileOrganization::LineSequential,
        HirFileOrganization::Relative,
        HirFileOrganization::Indexed,
    ]
    .into_iter()
    .enumerate()
    {
        let p = dir.join(format!("tx_{idx}.dat"));
        let mut sp = base_spec(
            (7, u32::try_from(idx).unwrap_or(0)),
            &format!("FTX{idx}"),
            org,
            WireAssignKind::Literal(p.to_string_lossy().into_owned()),
            8,
        );
        if org != HirFileOrganization::Sequential && org != HirFileOrganization::LineSequential {
            sp.access_mode = HirFileAccessMode::Dynamic;
        }
        if org == HirFileOrganization::Indexed {
            sp.primary_key_segments = vec![HirKeySegment {
                offset: 0,
                length: 4,
            }];
        }
        let w = enc_default(&sp);

        let _ignored = file_open(Some(&w), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = file_write(
            Some(&w),
            Some(b"K001INIT"),
            (0, 0),
            (1, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(CBL_OC_ROLLBACK(), 0);
        let _ignored = file_close(Some(&w), 0, Some(&mut st), 0);

        let _ignored = file_open(Some(&w), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = file_write(
            Some(&w),
            Some(b"K001BASE"),
            (0, 0),
            (1, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(CBL_OC_COMMIT(), 0);
        let _ignored = file_open(Some(&w), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = file_close(Some(&w), 0, Some(&mut st), 0);

        let _ignored = file_open(Some(&w), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
        let _ignored = file_write(
            Some(&w),
            Some(b"K002TEMP"),
            (0, 0),
            (2, 0, 0),
            Some(&mut st),
            0,
        );
        assert_eq!(CBL_OC_ROLLBACK(), 0);
        let _ignored = file_close(Some(&w), 0, Some(&mut st), 0);
    }

    let p_norb = dir.join("norb.dat");
    set_rt_env("IO_FNORB", "no_rollback");
    let sp_nr = base_spec(
        (7, 9),
        "FNORB",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(p_norb.to_string_lossy().into_owned()),
        4,
    );
    let w_nr = enc_default(&sp_nr);
    let _ignored = file_open(Some(&w_nr), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_nr),
        Some(b"KEEP"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(CBL_OC_COMMIT(), 0);
    unset_rt_env("IO_FNORB");
    let _ignored = file_write(
        Some(&w_nr),
        Some(b"NOCP"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    close_all_open_connectors();

    exercise_tx_rollback_open_modes(dir);
    exercise_io_tracing(dir);
}

/// Exercises `COMMIT` on `Input`/unlinked baselines and `ROLLBACK` across `Extend`, `Input`, and pipes.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_tx_rollback_open_modes(dir: &Path) {
    let mut st = [0_u8; 2];
    let sp_disp = base_spec(
        (7, 30),
        "FTX_DISP",
        HirFileOrganization::LineSequential,
        WireAssignKind::DisplayDevice,
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_disp)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );

    let p_unlink = dir.join("tx_unlink.txt");
    let _ignored = fs::write(&p_unlink, b"SEED\n");
    let mut sp_in = base_spec(
        (7, 31),
        "FTX_IN",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(p_unlink.to_string_lossy().into_owned()),
        4,
    );
    sp_in.sharing_mode = Some(HirFileSharingMode::AllOther);
    let _ignored = file_open(
        Some(&enc_default(&sp_in)),
        None,
        (0, 4),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = fs::remove_file(&p_unlink);
    assert_eq!(CBL_OC_COMMIT(), 0);
    let _ignored = file_close(Some(&enc_default(&sp_in)), 0, Some(&mut st), 0);
    let mut sp_ext_u = sp_in;
    sp_ext_u.identity = WireConnectorIdentity::UnitOwned {
        owner_unit: 7,
        owner_fc: 32,
    };
    sp_ext_u.optionality = HirFileOptionality::Optional;
    let w_ext_u = enc_default(&sp_ext_u);
    let _ignored = file_open(Some(&w_ext_u), None, (3, 4), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_ext_u),
        Some(b"NEW1"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    let _ignored = file_close(Some(&w_ext_u), 0, Some(&mut st), 0);

    let p_seq = dir.join("tx_ext_seq.dat");
    let mut sp_seq = base_spec(
        (7, 33),
        "FTX_ESEQ",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_seq.to_string_lossy().into_owned()),
        4,
    );
    sp_seq.optionality = HirFileOptionality::Optional;
    let w_seq = enc_default(&sp_seq);
    let _ignored = file_open(Some(&w_seq), None, (3, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_seq),
        Some(b"SEQ1"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    let _ignored = file_close(Some(&w_seq), 0, Some(&mut st), 0);
    exercise_tx_rollback_indexed(dir, &mut st);
}

/// Exercises `COMMIT` and `ROLLBACK` across `Output`, `Extend`, and `Input` `Indexed` open modes.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_tx_rollback_indexed(dir: &Path, st: &mut [u8; 2]) {
    let p_ix = dir.join("tx_ext_ix.idx");
    let mut spec_isam = base_spec(
        (7, 34),
        "FTX_EIX",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(p_ix.to_string_lossy().into_owned()),
        8,
    );
    spec_isam.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    let wire_isam = enc_default(&spec_isam);
    let _ignored = file_open(Some(&wire_isam), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(
        Some(&wire_isam),
        Some(b"1000BASE"),
        (0, 0),
        (0, 0, 0),
        Some(st),
        0,
    );
    assert_eq!(CBL_OC_COMMIT(), 0);
    let _ignored = file_close(Some(&wire_isam), 0, Some(st), 0);

    let _ignored = file_open(Some(&wire_isam), None, (3, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(
        Some(&wire_isam),
        Some(b"2000TEMP"),
        (0, 0),
        (0, 0, 0),
        Some(st),
        0,
    );
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    let _ignored = file_close(Some(&wire_isam), 0, Some(st), 0);

    let _ignored = file_open(Some(&wire_isam), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(
        Some(&wire_isam),
        Some(b"3000TEMP"),
        (0, 0),
        (0, 0, 0),
        Some(st),
        0,
    );
    let _ignored = file_close(Some(&wire_isam), 0, Some(st), 0);
    let _ignored = file_open(Some(&wire_isam), None, (0, 0), (0, 0, 0, 0), Some(st), 0);
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    close_all_open_connectors();
}

/// Exercises `COB_TRACE_IO` (both `stderr` and `COB_TRACE_FILE`) across `Sequential`, `Relative`, and `Indexed`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_io_tracing(dir: &Path) {
    let mut st = [0_u8; 2];
    let trace_f = dir.join("io_trace.log");
    set_rt_env("COB_TRACE_IO", "1");
    set_rt_env("COB_TRACE_FILE", &dir.to_string_lossy());
    let sp_bad_tr = base_spec(
        (7, 19),
        "FTRBAD",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(dir.join("tr_bad.dat").to_string_lossy().into_owned()),
        4,
    );
    let _ignored = file_open(
        Some(&enc_default(&sp_bad_tr)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&enc_default(&sp_bad_tr)), 0, Some(&mut st), 0);
    set_rt_env("COB_TRACE_FILE", &trace_f.to_string_lossy());

    let p_s = dir.join("tr_seq.dat");
    let sp_s = base_spec(
        (7, 20),
        "FTRS",
        HirFileOrganization::Sequential,
        WireAssignKind::Literal(p_s.to_string_lossy().into_owned()),
        4,
    );
    let w_s = enc_default(&sp_s);
    let _ignored = file_open(Some(&w_s), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_s),
        Some(b"ABCD"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_s), 0, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_s), None, (3, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_s), 0, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_s), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let mut rbuf = [0_u8; 4];
    let _ignored = file_read(
        Some(&w_s),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&w_s), Some(b"EFGH"), 0, 0, Some(&mut st), 0);
    let _ignored = file_delete(Some(&w_s), Some(&rbuf), 0, 0, Some(&mut st), 0);
    let _ignored = file_start(
        Some(&w_s),
        Some(&rbuf),
        (0, 0, 0),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&w_s),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_close(Some(&w_s), 0, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_s), None, (0, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_close(Some(&w_s), 0, Some(&mut st), 0);

    unset_rt_env("COB_TRACE_FILE");
    exercise_io_tracing_rel_and_ix(dir, rbuf);
    unset_rt_env("COB_TRACE_IO");

    let mut logged = String::new();
    if let Ok(mut f) = fs::File::open(&trace_f) {
        let _ignored = f.read_to_string(&mut logged);
    }
    assert!(logged.contains("FTRS"));
}

/// Exercises `COB_TRACE_IO` over `Relative` (`Record#`) and `Indexed` (`Key`) verbs.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
/// * `seed_rec` - 4-byte seed record buffer.
fn exercise_io_tracing_rel_and_ix(dir: &Path, seed_rec: [u8; 4]) {
    let mut st = [0_u8; 2];
    let mut rbuf = seed_rec;
    let mut sp_r = base_spec(
        (7, 21),
        "FTRR",
        HirFileOrganization::Relative,
        WireAssignKind::Literal(dir.join("tr_rel.dat").to_string_lossy().into_owned()),
        4,
    );
    sp_r.access_mode = HirFileAccessMode::Dynamic;
    sp_r.relative_key_digits = 3;
    let w_r = enc_default(&sp_r);
    let _ignored = file_open(Some(&w_r), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_r),
        Some(b"R001"),
        (0, 0),
        (1, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w_r), 0, Some(&mut st), 0);
    let _ignored = file_open(Some(&w_r), None, (2, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w_r),
        Some(b"R002"),
        (0, 0),
        (2, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_start(
        Some(&w_r),
        Some(&rbuf),
        (2, 0, 1),
        None,
        0,
        (0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&w_r),
        Some(&mut rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_read(
        Some(&w_r),
        Some(&mut rbuf),
        0,
        (2, 0, 2),
        None,
        (0, 0, 0),
        Some(&mut st),
    );
    let _ignored = file_rewrite(Some(&w_r), Some(b"R02U"), 2, 0, Some(&mut st), 0);
    let _ignored = file_delete(Some(&w_r), Some(&rbuf), 2, 0, Some(&mut st), 0);
    let _ignored = file_close(Some(&w_r), 0, Some(&mut st), 0);
    exercise_io_tracing_dynamic_ix(dir, &mut st);
    exercise_io_tracing_seq_rel_and_ix(dir, &mut rbuf, &mut st);
}

/// Exercises `COB_TRACE_IO` over `Dynamic` `Indexed` `READ`, `START`, and `DELETE` verbs.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
fn exercise_io_tracing_dynamic_ix(dir: &Path, st: &mut [u8; 2]) {
    let mut sp_i = base_spec(
        (7, 22),
        "FTRI",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("tr_ix.idx").to_string_lossy().into_owned()),
        8,
    );
    sp_i.access_mode = HirFileAccessMode::Dynamic;
    sp_i.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    sp_i.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 4,
        }],
        duplicates: HirDuplicateKeyPolicy::WithDuplicates,
        suppression: None,
    }];
    let w_i = enc_default(&sp_i);
    let _ignored = file_open(Some(&w_i), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(
        Some(&w_i),
        Some(b"K001A001"),
        (0, 0),
        (0, 0, 0),
        Some(st),
        0,
    );
    let _ignored = file_close(Some(&w_i), 0, Some(st), 0);
    let _ignored = file_open(Some(&w_i), None, (2, 0), (0, 0, 0, 0), Some(st), 0);
    let mut ibuf = *b"K001A001";
    let _ignored = file_read(
        Some(&w_i),
        Some(&mut ibuf),
        0,
        (2, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_read(
        Some(&w_i),
        Some(&mut ibuf),
        0,
        (2, 1, 0),
        Some(b"A001"),
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_start(
        Some(&w_i),
        Some(&ibuf),
        (0, 0, 0),
        None,
        0,
        (0, 0),
        Some(st),
    );
    let _ignored = file_read(
        Some(&w_i),
        Some(&mut ibuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_start(
        Some(&w_i),
        Some(&ibuf),
        (0, 1, 0),
        Some(b"A0"),
        2,
        (0, 0),
        Some(st),
    );
    let _ignored = file_delete(Some(&w_i), Some(&ibuf), 0, 0, Some(st), 0);
    let _ignored = file_close(Some(&w_i), 0, Some(st), 0);
}

/// Exercises `COB_TRACE_IO` over `Sequential`-access `Relative` and `Indexed` connectors.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `rbuf` - Test `&mut [u8; 4]` rbuf argument.
/// * `st` - Test `&mut [u8; 2]` st argument.
fn exercise_io_tracing_seq_rel_and_ix(dir: &Path, rbuf: &mut [u8; 4], st: &mut [u8; 2]) {
    let mut ibuf = *b"K001DATA";
    let sp_rs = base_spec(
        (7, 23),
        "FTRRS",
        HirFileOrganization::Relative,
        WireAssignKind::Literal(dir.join("tr_rels.dat").to_string_lossy().into_owned()),
        4,
    );
    let w_rs = enc_default(&sp_rs);
    let _ignored = file_open(Some(&w_rs), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(Some(&w_rs), Some(b"RS01"), (0, 0), (0, 0, 0), Some(st), 0);
    let _ignored = file_close(Some(&w_rs), 0, Some(st), 0);
    let _ignored = file_open(Some(&w_rs), None, (2, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_read(
        Some(&w_rs),
        Some(rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_rewrite(Some(&w_rs), Some(b"RS1U"), 0, 0, Some(st), 0);
    let _ignored = file_delete(Some(&w_rs), Some(rbuf), 0, 0, Some(st), 0);
    let _ignored = file_read(
        Some(&w_rs),
        Some(rbuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_close(Some(&w_rs), 0, Some(st), 0);

    let spec_seq_idx = base_spec(
        (7, 24),
        "FTRIS",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(dir.join("tr_ixs.idx").to_string_lossy().into_owned()),
        8,
    );
    let wire_seq_idx = enc_default(&spec_seq_idx);
    let _ignored = file_open(Some(&wire_seq_idx), None, (1, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_write(
        Some(&wire_seq_idx),
        Some(b"K001DATA"),
        (0, 0),
        (0, 0, 0),
        Some(st),
        0,
    );
    let _ignored = file_close(Some(&wire_seq_idx), 0, Some(st), 0);
    let _ignored = file_open(Some(&wire_seq_idx), None, (2, 0), (0, 0, 0, 0), Some(st), 0);
    let _ignored = file_read(
        Some(&wire_seq_idx),
        Some(&mut ibuf),
        0,
        (0, 0, 0),
        None,
        (0, 0, 0),
        Some(st),
    );
    let _ignored = file_delete(Some(&wire_seq_idx), Some(&ibuf), 0, 0, Some(st), 0);
    let _ignored = file_close(Some(&wire_seq_idx), 0, Some(st), 0);
}

/// Exercises `CBL_*_VFILE*` and `EXTFH` (`FCD2`/`FCD3`/`KDB`, `GetInfo`, `DeleteFile`, and all session ops).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn abi_vfile_and_extfh_fcd2_fcd3_complete_matrix() -> Result<()> {
    let _g = lock_clean();
    let dir = make_test_dir("extfh");

    let mut hid: u16 = 0;
    let mut vst = [0_u8; 2];
    assert_eq!(vfile_open(None, Some(&mut vst)), -1);
    assert_eq!(vfile_open(Some(&mut hid), None), -1);
    assert_eq!(vfile_open(Some(&mut hid), Some(&mut vst)), 0);
    assert_eq!(vfile_write(true, u32::from(hid), 0, None, 4), -1);
    assert_eq!(vfile_write(true, u32::from(hid), 0, None, 0), 0);
    assert_eq!(vfile_write(false, u32::from(hid), 0, Some(b"ABCD"), 0), 0);
    assert_eq!(vfile_write(true, u32::from(hid), 4, Some(b"EFGH"), 0), 0);
    enter_module_and_arm_io_site("VMOD", "vf.cob", "P;7", "CALL");
    assert_eq!(
        vfile_write(false, 0, 0, Some(b"A"), 0),
        VFILE_HEAP_OUT_OF_BOUNDS
    );
    assert_eq!(
        vfile_write(false, 999, 0, Some(b"A"), 0),
        VFILE_HEAP_OUT_OF_BOUNDS
    );
    leave_module_and_clear_io_site();

    let mut rbuf = [0_u8; 4];
    assert_eq!(vfile_read(true, u32::from(hid), 0, None, 4), -1);
    assert_eq!(vfile_read(true, u32::from(hid), 0, None, 0), 0);
    assert_eq!(vfile_read(false, u32::from(hid), 0, Some(&mut rbuf), 0), 0);
    assert_eq!(&rbuf, b"ABCD");
    assert_eq!(vfile_read(true, u32::from(hid), 4, Some(&mut rbuf), 0), 0);
    assert_eq!(&rbuf, b"EFGH");
    assert_eq!(
        vfile_read(false, 999, 0, Some(&mut rbuf), 0),
        VFILE_HEAP_OUT_OF_BOUNDS
    );
    assert_eq!(CBL_CLOSE_VFILE(u32::from(hid)), 0);
    assert_eq!(CBL_CLOSE_VFILE(999), VFILE_HEAP_OUT_OF_BOUNDS);

    exercise_extfh_guards_and_isam(&dir)?;
    exercise_extfh_edge_cases(&dir);
    exercise_extfh_fcd2_orgs(&dir);
    Ok(())
}

/// Exercises `EXTFH` boundary guards, `GetInfo` (`0x0006`), `DeleteFile`, and full `FCD3` ISAM lifecycle.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Errors
///
/// Returns `CoblangError` if `exercise_extfh_isam_kdb_open_and_query` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_extfh_guards_and_isam(dir: &Path) -> Result<()> {
    let op_open_out = ExtfhOp::Open(OpenMode::Output).encode();
    let mut bad_fcd = [0_u8; FCD3_BYTE_LEN];
    assert_eq!(extfh_call(None, Some(&mut bad_fcd)), -1);
    assert_eq!(extfh_call(Some(&op_open_out), None), -1);

    let mut fcd = [0_u8; FCD3_BYTE_LEN];
    put_be16(&mut fcd, 2, 216);
    set_u8(&mut fcd, 4, 1);
    set_u8(&mut fcd, 5, 2);
    set_u8(&mut fcd, 6, 8);
    set_u8(&mut fcd, 7, 0x80);
    assert_eq!(extfh_call(Some(&[0xFA, 0x77]), Some(&mut fcd)), 0);
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));

    assert_eq!(
        extfh_call(Some(&ExtfhOp::Commit.encode()), Some(&mut fcd)),
        0
    );
    assert_eq!(
        extfh_call(Some(&ExtfhOp::Rollback.encode()), Some(&mut fcd)),
        0
    );
    assert_eq!(
        extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(&mut fcd)),
        0
    );
    assert_eq!(fcd.get(..2), Some([b'9', 141].as_slice()));
    assert_eq!(
        extfh_call(Some(&ExtfhOp::DeleteFile.encode()), Some(&mut fcd)),
        0
    );
    assert_eq!(fcd.get(..2), Some([b'9', 141].as_slice()));
    assert_eq!(extfh_call(Some(&op_open_out), Some(&mut fcd)), 0);
    assert_eq!(fcd.get(..2), Some([b'9', 141].as_slice()));
    assert_eq!(
        extfh_call(
            Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
            Some(&mut fcd),
        ),
        0
    );
    assert_eq!(fcd.get(..2), Some(b"42".as_slice()));
    for stale_op in [
        ExtfhOp::Flush.encode(),
        ExtfhOp::Unlock.encode(),
        ExtfhOp::ReadNext.encode(),
        ExtfhOp::Write.encode(),
        ExtfhOp::Rewrite.encode(),
        ExtfhOp::Delete.encode(),
        ExtfhOp::Start(StartRelation::Equal).encode(),
    ] {
        let _ignored = extfh_call(Some(&stale_op), Some(&mut fcd));
    }

    exercise_extfh_isam_kdb_open_and_query(dir, &mut fcd)?;
    exercise_extfh_isam_session_ops(&mut fcd);
    Ok(())
}

/// Exercises `EXTFH` `INDEXED` KDB creation, `GetInfo` (`0x0006`), and header key reload.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
/// * `fcd` - Mutable `FCD3` buffer.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_extfh_isam_kdb_open_and_query(dir: &Path, fcd: &mut [u8; FCD3_BYTE_LEN]) -> Result<()> {
    let idx_path = dir.join("ext_isam.idx");
    let fname_s = idx_path.to_string_lossy().into_owned();
    let mut fname_buf = vec![b' '; 256];
    for (d, &s) in fname_buf.iter_mut().zip(fname_s.as_bytes().iter()) {
        *d = s;
    }
    let mut col_ranks = [0_u8; 256];
    for (i, b) in col_ranks.iter_mut().enumerate() {
        *b = u8::try_from(i).unwrap_or(0);
    }
    let mut rec_buf = *b"K001A001P001";
    let mut kdb_buf = [0_u8; 256];
    let _ignored = encode_kdb_block(
        &[
            KdbKeyEntry {
                allow_duplicates: false,
                suppress_char: None,
                is_numeric: false,
                components: vec![KdbComponent {
                    offset: 0,
                    length: 4,
                }],
            },
            KdbKeyEntry {
                allow_duplicates: true,
                suppress_char: Some(b' '),
                is_numeric: true,
                components: vec![KdbComponent {
                    offset: 4,
                    length: 4,
                }],
            },
            KdbKeyEntry {
                allow_duplicates: false,
                suppress_char: None,
                is_numeric: false,
                components: vec![KdbComponent {
                    offset: 8,
                    length: 4,
                }],
            },
        ],
        &mut kdb_buf,
    )?;

    put_be16(fcd, 54, 0);
    put_be16(fcd, 66, 4);
    put_be32(fcd, 88, 12);
    put_be32(fcd, 92, 12);
    put_be32(fcd, 96, 12);
    put_ptr64(fcd, 152, rec_buf.as_mut_ptr().expose_provenance());
    put_ptr64(fcd, 160, fname_buf.as_ptr().expose_provenance());
    put_ptr64(fcd, 176, kdb_buf.as_mut_ptr().expose_provenance());
    put_ptr64(fcd, 184, col_ranks.as_ptr().expose_provenance());

    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"35".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::DeleteFile.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));

    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"41".as_slice()));

    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    rec_buf.copy_from_slice(b"K002A002P002");
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Flush.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::Unlock.encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );

    let mut q_kdb = [0_u8; 256];
    put_be16(&mut q_kdb, 0, 256);
    put_ptr64(fcd, 176, q_kdb.as_mut_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
    put_ptr64(fcd, 176, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));

    put_be32(fcd, 88, 0);
    put_be32(fcd, 92, 0);
    put_be32(fcd, 96, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Io).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
    put_ptr64(fcd, 160, 0);
    put_ptr64(fcd, 184, 0);
    Ok(())
}

/// Exercises `EXTFH` `START`, `READ`, `REWRITE`, `DELETE`, null `record_addr`, and `Close` on an open `FCD3` ISAM file.
///
/// # Arguments
///
/// * `fcd` - Mutable `FCD3` buffer with an open `Io` ISAM session.
fn exercise_extfh_isam_session_ops(fcd: &mut [u8; FCD3_BYTE_LEN]) {
    let mut rec_buf = *b"K001        ";
    put_ptr64(fcd, 152, rec_buf.as_mut_ptr().expose_provenance());
    for srel in [
        StartRelation::Equal,
        StartRelation::Greater,
        StartRelation::GreaterOrEqual,
        StartRelation::Less,
        StartRelation::LessOrEqual,
    ] {
        rec_buf.copy_from_slice(b"K001        ");
        let _ignored = extfh_call(Some(&ExtfhOp::Start(srel).encode()), Some(fcd));
    }
    let _ignored = extfh_call(Some(&ExtfhOp::ReadNext.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::ReadPrevious.encode()), Some(fcd));
    put_be16(fcd, 60, 1);
    rec_buf.copy_from_slice(b"    A002    ");
    let _ignored = extfh_call(Some(&ExtfhOp::ReadRandom.encode()), Some(fcd));
    put_be16(fcd, 60, 99);
    let _ignored = extfh_call(Some(&ExtfhOp::ReadRandom.encode()), Some(fcd));
    put_be16(fcd, 60, 0);
    put_be16(fcd, 66, 0);
    rec_buf.copy_from_slice(b"K002A002UPD!");
    let _ignored = extfh_call(Some(&ExtfhOp::Rewrite.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Delete.encode()), Some(fcd));

    put_ptr64(fcd, 152, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::ReadNext.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Rewrite.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Delete.encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Start(StartRelation::Equal).encode()),
        Some(fcd),
    );
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );
}

/// Exercises `EXTFH` empty/directory/non-ISAM/device paths, KDB-free `Indexed`, and invalid KDB bounds.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_extfh_edge_cases(dir: &Path) {
    let mut fcd = [0_u8; FCD3_BYTE_LEN];
    put_be16(&mut fcd, 2, 216);
    set_u8(&mut fcd, 4, 1);

    let ex_isam = dir.join("ext_isam.idx");
    let ex_s = ex_isam.to_string_lossy().into_owned();
    put_be16(&mut fcd, 54, u16::try_from(ex_s.len()).unwrap_or(0));
    put_ptr64(&mut fcd, 160, ex_s.as_ptr().expose_provenance());
    set_u8(&mut fcd, 5, 2);
    let _ignored = extfh_call(Some(&ExtfhOp::DeleteFile.encode()), Some(&mut fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));

    let empty_name = [b' '; 16];
    put_be16(&mut fcd, 54, 16);
    put_ptr64(&mut fcd, 160, empty_name.as_ptr().expose_provenance());
    set_u8(&mut fcd, 5, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(&mut fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Open(OpenMode::Output).encode()),
        Some(&mut fcd),
    );
    assert_eq!(fcd.get(..2), Some(b"31".as_slice()));

    let dir_s = dir.to_string_lossy().into_owned();
    put_be16(&mut fcd, 54, u16::try_from(dir_s.len()).unwrap_or(0));
    put_ptr64(&mut fcd, 160, dir_s.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(&mut fcd));
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::DeleteFile.encode()), Some(&mut fcd));
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));

    let non_isam = dir.join("plain.txt");
    let _ignored = fs::write(&non_isam, b"NOT_ISAM_DATA");
    let ni_s = non_isam.to_string_lossy().into_owned();
    put_be16(&mut fcd, 54, u16::try_from(ni_s.len()).unwrap_or(0));
    put_ptr64(&mut fcd, 160, ni_s.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(&mut fcd));
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));
    set_u8(&mut fcd, 5, 2);
    set_u8(&mut fcd, 7, 0x80);
    put_ptr64(&mut fcd, 176, 0);
    let _ignored = extfh_call(
        Some(&ExtfhOp::Open(OpenMode::Input).encode()),
        Some(&mut fcd),
    );

    let ext_np = dir.join("ext_noperm.idx");
    let _ignored = fs::write(&ext_np, b"x");
    #[cfg(windows)]
    let ext_excl_lock = {
        use std::os::windows::fs::OpenOptionsExt as _;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&ext_np)
            .ok()
    };
    #[cfg(not(windows))]
    set_test_path_mode(&ext_np, 0o000);
    let perm_path_str = ext_np.to_string_lossy().into_owned();
    put_be16(
        &mut fcd,
        54,
        u16::try_from(perm_path_str.len()).unwrap_or(0),
    );
    put_ptr64(&mut fcd, 160, perm_path_str.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(&mut fcd));
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Open(OpenMode::Input).encode()),
        Some(&mut fcd),
    );
    #[cfg(windows)]
    drop(ext_excl_lock);
    set_test_path_mode(&ext_np, 0o600);

    for special_nm in ["< echo x", ":CE:"] {
        put_be16(&mut fcd, 54, u16::try_from(special_nm.len()).unwrap_or(0));
        put_ptr64(&mut fcd, 160, special_nm.as_ptr().expose_provenance());
        let _ignored = extfh_call(Some(&ExtfhOp::DeleteFile.encode()), Some(&mut fcd));
    }

    exercise_extfh_nokdb_and_bad_kdb(dir, &mut fcd);
    exercise_extfh_varying_and_exact_suppress(dir, &mut fcd);
}

/// Exercises KDB-free `Indexed` creation, stale `handle_addr` close `"42"`, and out-of-bounds KDB `"30"`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `fcd` - Test `&mut [u8; FCD3_BYTE_LEN]` fcd argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_extfh_nokdb_and_bad_kdb(dir: &Path, fcd: &mut [u8; FCD3_BYTE_LEN]) {
    let new_ix = dir.join("nokdb.idx");
    let nokdb_path_str = new_ix.to_string_lossy().into_owned();
    let mut rec = *b"K1DATA!!";
    put_be16(fcd, 54, u16::try_from(nokdb_path_str.len()).unwrap_or(0));
    set_u8(fcd, 5, 2);
    set_u8(fcd, 6, 4);
    set_u8(fcd, 7, 0x80);
    set_u8(fcd, 8, 1);
    set_u8(fcd, 19, 0x20);
    put_be16(fcd, 66, 2);
    put_be32(fcd, 88, 6);
    put_be32(fcd, 92, 0);
    put_be32(fcd, 96, 8);
    put_ptr64(fcd, 152, rec.as_mut_ptr().expose_provenance());
    put_ptr64(fcd, 160, nokdb_path_str.as_ptr().expose_provenance());
    put_ptr64(fcd, 176, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    put_be32(fcd, 88, 0);
    rec.copy_from_slice(b"K2DATA!!");
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );

    set_u8(fcd, 7, 1);
    put_ptr64(fcd, 144, 0xDEAD_BEEF);
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );
    assert_eq!(fcd.get(..2), Some(b"42".as_slice()));
    set_u8(fcd, 7, 0x80);
    put_ptr64(fcd, 144, 0);

    let mut bad_kdb = [0_u8; 128];
    let _ignored = encode_kdb_block(
        &[KdbKeyEntry {
            allow_duplicates: false,
            suppress_char: None,
            is_numeric: false,
            components: vec![KdbComponent {
                offset: 50,
                length: 4,
            }],
        }],
        &mut bad_kdb,
    );
    put_ptr64(fcd, 176, bad_kdb.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));
}

/// Exercises `EXTFH` `Varying` `Sequential`, corrupt KDB fallback, NUL-padded filenames, and `WhenExactPadded` reload.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
/// * `fcd` - Mutable `FCD3` buffer.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_extfh_varying_and_exact_suppress(dir: &Path, fcd: &mut [u8; FCD3_BYTE_LEN]) {
    let mut rec = *b"K1DATA!!";
    let mut corrupt_kdb = [0xFF_u8; 32];
    put_be16(&mut corrupt_kdb, 0, 14);
    put_be16(&mut corrupt_kdb, 6, 2);
    let ck_path = dir.join("ckdb.idx").to_string_lossy().into_owned();
    put_be16(fcd, 54, u16::try_from(ck_path.len()).unwrap_or(0));
    set_u8(fcd, 5, 2);
    set_u8(fcd, 7, 1);
    set_u8(fcd, 8, 0);
    set_u8(fcd, 19, 0);
    put_be32(fcd, 92, 8);
    put_be32(fcd, 96, 8);
    put_ptr64(fcd, 144, 0xDEAD_BEEF);
    put_ptr64(fcd, 152, rec.as_mut_ptr().expose_provenance());
    put_ptr64(fcd, 160, ck_path.as_ptr().expose_provenance());
    put_ptr64(fcd, 176, corrupt_kdb.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );

    let miss_in = dir.join("no_such_extfh.seq").to_string_lossy().into_owned();
    set_u8(fcd, 5, 1);
    set_u8(fcd, 7, 0x80);
    put_be16(fcd, 54, u16::try_from(miss_in.len()).unwrap_or(0));
    put_ptr64(fcd, 160, miss_in.as_ptr().expose_provenance());
    put_ptr64(fcd, 176, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Input).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"35".as_slice()));

    let mut nul_fname = [b' '; 256];
    let vseq_p = dir.join("ext_vseq.dat").to_string_lossy().into_owned();
    for (d, &s) in nul_fname.iter_mut().zip(vseq_p.as_bytes().iter()) {
        *d = s;
    }
    if let Some(slot) = nul_fname.get_mut(vseq_p.len()) {
        *slot = 0;
    }
    set_u8(fcd, 5, 1);
    set_u8(fcd, 7, 0x80);
    set_u8(fcd, 8, 1);
    put_be16(fcd, 54, 0);
    put_be32(fcd, 88, 6);
    put_be32(fcd, 92, 12);
    put_be32(fcd, 96, 8);
    put_ptr64(fcd, 160, nul_fname.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );

    put_be32(fcd, 88, 6);
    put_be32(fcd, 92, 4);
    put_be32(fcd, 96, 8);
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    put_be32(fcd, 88, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    set_u8(fcd, 8, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );

    exercise_extfh_exact_suppress_reload(dir, fcd);
}

/// Exercises `EXTFH` `GetInfo` (`COB_FILE_PATH` probe + `WhenExactPadded`) and `Input`-mode `ReadRandom`/`Write`/`Rewrite`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
/// * `fcd` - Mutable `FCD3` buffer.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_extfh_exact_suppress_reload(dir: &Path, fcd: &mut [u8; FCD3_BYTE_LEN]) {
    let ex_path = dir.join("exact_sup.idx");
    let mut sp = base_spec(
        (8, 20),
        "FEXSUP",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(ex_path.to_string_lossy().into_owned()),
        12,
    );
    sp.access_mode = HirFileAccessMode::Dynamic;
    sp.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    sp.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 4,
        }],
        duplicates: HirDuplicateKeyPolicy::Unique,
        suppression: Some(HirAltKeySuppression::WhenExactBytes(b"XXXX".to_vec())),
    }];
    let mut st = [0_u8; 2];
    let w = enc_default(&sp);
    let _ignored = file_open(Some(&w), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w),
        Some(b"K001XXXXDATA"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w), 0, Some(&mut st), 0);

    let empty_sub = dir.join("empty_ext");
    let _ignored = fs::create_dir_all(&empty_sub);
    set_rt_env(
        "COB_FILE_PATH",
        &format!("{}:{}", empty_sub.display(), dir.display()),
    );
    let rel_nm = "exact_sup.idx";
    let mut q_kdb = [0_u8; 256];
    put_be16(&mut q_kdb, 0, 256);
    let mut rbuf = *b"K001        ";
    set_u8(fcd, 5, 2);
    set_u8(fcd, 6, 8);
    set_u8(fcd, 7, 0x80);
    set_u8(fcd, 8, 0);
    put_be16(fcd, 54, u16::try_from(rel_nm.len()).unwrap_or(0));
    put_be16(fcd, 60, 0);
    put_be16(fcd, 66, 0);
    put_be32(fcd, 92, 12);
    put_be32(fcd, 96, 12);
    put_ptr64(fcd, 152, rbuf.as_mut_ptr().expose_provenance());
    put_ptr64(fcd, 160, rel_nm.as_ptr().expose_provenance());
    put_ptr64(fcd, 176, q_kdb.as_mut_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));

    put_ptr64(fcd, 176, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Input).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::ReadRandom.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Rewrite.encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );
    unset_rt_env("COB_FILE_PATH");
}

/// Exercises `EXTFH` `FCD2` (`124` bytes) across `Relative`, `LineSequential`, and `Sequential`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_extfh_fcd2_orgs(dir: &Path) {
    let mut rec = *b"K1DATA!!";
    let mut fcd2 = [0_u8; FCD2_64_BYTE_LEN];
    let rel_p = dir.join("ext_rel.dat");
    let rel_s = rel_p.to_string_lossy().into_owned();
    set_u8(&mut fcd2, 4, 0);
    set_u8(&mut fcd2, 5, 3);
    set_u8(&mut fcd2, 6, 0);
    set_u8(&mut fcd2, 7, 0x80);
    put_be16(&mut fcd2, 11, u16::try_from(rel_s.len()).unwrap_or(0));
    put_be16(&mut fcd2, 42, 8);
    put_be16(&mut fcd2, 52, 8);
    put_be16(&mut fcd2, 54, 8);
    put_ptr64(&mut fcd2, 60, rec.as_mut_ptr().expose_provenance());
    put_ptr64(&mut fcd2, 68, rel_s.as_ptr().expose_provenance());
    let _ignored = extfh_call(
        Some(&ExtfhOp::Open(OpenMode::Output).encode()),
        Some(&mut fcd2),
    );
    assert_eq!(fcd2.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(&mut fcd2));
    assert_eq!(fcd2.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::Unlock.encode()), Some(&mut fcd2));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(&mut fcd2),
    );
    let _ignored = extfh_call(
        Some(&ExtfhOp::Open(OpenMode::Input).encode()),
        Some(&mut fcd2),
    );
    assert_eq!(fcd2.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::ReadNext.encode()), Some(&mut fcd2));

    let sp_open = base_spec(
        (8, 0),
        "FOPEN",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(dir.join("open_ls.txt").to_string_lossy().into_owned()),
        4,
    );
    let mut st = [0_u8; 2];
    let _ignored = file_open(
        Some(&enc_default(&sp_open)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    close_all_open_connectors();

    for (org_b, acc_b, tag) in [
        (0_u8, 0_u8, "ls2.txt"),
        (1, 0, "seq2.dat"),
        (3, 4, "rel2.dat"),
    ] {
        let p = dir.join(tag);
        let ps = p.to_string_lossy().into_owned();
        set_u8(&mut fcd2, 5, org_b);
        set_u8(&mut fcd2, 6, acc_b);
        set_u8(&mut fcd2, 7, 0x80);
        put_be16(&mut fcd2, 11, u16::try_from(ps.len()).unwrap_or(0));
        put_ptr64(&mut fcd2, 28, 0);
        put_ptr64(&mut fcd2, 68, ps.as_ptr().expose_provenance());
        put_ptr64(&mut fcd2, 76, 0);
        let _ignored = extfh_call(
            Some(&ExtfhOp::Open(OpenMode::Output).encode()),
            Some(&mut fcd2),
        );
        assert_eq!(fcd2.get(..2), Some(b"00".as_slice()));
        let _ignored = extfh_call(
            Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
            Some(&mut fcd2),
        );
    }
}

/// Verifies Windows `cmd.exe` pipe command normalization, `.exe` local-command probing, and ISAM regular-file ancestor status `"30"`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn windows_pipe_normalization_and_isam_file_ancestor_coverage() -> Result<()> {
    use coblang_rt::fileio_abi::{
        has_file_ancestor, is_missing_local_command_with_probe,
        normalize_windows_pipe_command_with_probe,
    };

    let _g = lock_clean();
    assert_eq!(
        normalize_windows_pipe_command_with_probe("  sh ./provider ./in", &|_| false),
        "sh ./provider ./in"
    );
    assert_eq!(
        normalize_windows_pipe_command_with_probe("./prog    HELLO", &|p| {
            p == Path::new(r".\prog")
        }),
        r".\prog    HELLO"
    );
    assert_eq!(
        normalize_windows_pipe_command_with_probe("./prog    HELLO", &|p| {
            p == Path::new(r".\prog.exe")
        }),
        r".\prog.exe    HELLO"
    );
    assert_eq!(
        normalize_windows_pipe_command_with_probe("./missing", &|_| false),
        r".\missing"
    );

    assert!(is_missing_local_command_with_probe("   ", &|_| true));
    assert!(!is_missing_local_command_with_probe("sh ./p", &|_| false));
    assert!(!is_missing_local_command_with_probe("./prog ECHO", &|p| {
        p == Path::new("./prog")
    }));
    assert!(!is_missing_local_command_with_probe("./prog ECHO", &|p| {
        p == Path::new("./prog.exe")
    }));
    assert!(is_missing_local_command_with_probe(
        "./missing ECHO",
        &|_| false
    ));

    let dir = std::env::temp_dir().join(format!("coblang-10f-fanc-{}", std::process::id()));
    let _ignored = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let regular_parent = dir.join("nosubhere");
    let nested_isam = regular_parent.join("MYFILE0");
    assert!(!has_file_ancestor(&nested_isam));
    fs::write(&regular_parent, b"Test\n")?;
    assert!(has_file_ancestor(&nested_isam));

    let mut sp_ix = base_spec(
        (91, 0),
        "FILE0",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(nested_isam.to_string_lossy().into_owned()),
        10,
    );
    sp_ix.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 10,
    }];
    let mut st = [0_u8; 2];
    let _ignored = file_open(
        Some(&enc_default(&sp_ix)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        INLINE_FLAG_HAS_ON,
    );
    assert_eq!(&st, b"30");
    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
