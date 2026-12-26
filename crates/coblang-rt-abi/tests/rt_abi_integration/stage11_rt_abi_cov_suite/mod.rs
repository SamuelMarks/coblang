//! Modularized integration tests for `stage11_rt_abi_cov_suite`.

use crate::common_locks::GLOBAL_RT_ABI_LOCK as S11_LOCK;
use coblang_common::Result;
use coblang_decimal::PackedSignPolicy;
use coblang_dynload::{ResolvedEntrySymbol, register_in_binary_module};
use coblang_hir::{
    HirAltKeySuppression, HirDuplicateKeyPolicy, HirFileAccessMode, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirKeySegment, HirPrintAdvancingMode, HirRecordFormat,
    HirType, JustifiedSpec,
};
use coblang_intrinsics::IntrinsicId;
use coblang_pic::MoveFieldDesc;
use coblang_rt::{
    ActiveModuleFrame, CBL_CREATE_FILE, CBL_DELETE_FILE, CBL_OPEN_FILE, COB_TYPE_NUMERIC_BINARY,
    CobPosixStatBuf, cob_builtins_abi, cob_call,
    cob_lifecycle_abi::{AnyNumericWriteback, ScalarParamAttr},
    cob_tidy, coblang_rt_get_call_param, coblang_rt_m12_begin, coblang_rt_m12_eval_bytes,
    coblang_rt_m12_push_bytes_arg, coblang_rt_m12_series_begin, coblang_rt_m12_series_end,
    coblang_rt_m13_debug_prepare, coblang_rt_m13_set_stmt_loc, coblang_rt_move_desc,
    fileio_abi::{
        CBL_OC_COMMIT, CBL_OC_ROLLBACK, EXTFH, coblang_rt_file_close, coblang_rt_file_fatal_abort,
        coblang_rt_file_fh_fcd_ptr, coblang_rt_file_fh_keydef_ptr, coblang_rt_file_open,
        coblang_rt_file_rewrite, coblang_rt_file_write, set_suppress_fatal_exit_for_tests,
        test_support,
    },
    m12_abi::reset_m12_state,
    m13_abi::{current_armed_source_and_line, emit_runtime_abort_dump, reset_m13_state},
    with_c_abi_state,
};
use coblang_rt_core::{
    desc_codec::{RuntimeFieldSpec, encode_field_spec},
    fileio_wire::{
        DynamicAssignStorageKind, FileConnectorWireExt, FileConnectorWireSpec, FileDialectProfile,
        WireAltKey, WireAssignKind, WireConnectorIdentity, WireKeyCollationOverride,
        encode_file_connector_spec_with_ext, encode_file_connector_spec_with_key_col,
    },
    with_global_runtime,
};
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicU64, Ordering};

/// Shared helper slice `helpers_ext`.
mod helpers_ext;
use self::helpers_ext::*;
/// Child test slice `stage11_fileio_c_caller_and_console`.
mod stage11_fileio_c_caller_and_console;

/// Monotonic scratch directory sequence counter.
static S11_SEQ: AtomicU64 = AtomicU64::new(1);

/// Acquires [`S11_LOCK`] and resets process-global runtime state to a clean baseline.
fn acquire_clean_guard() -> MutexGuard<'static, ()> {
    let g = S11_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cob_tidy();
    reset_m12_state();
    reset_m13_state();
    set_suppress_fatal_exit_for_tests(true);
    with_c_abi_state(|st| {
        st.stop_run_exit_enabled = false;
    });
    g
}

/// Creates a unique scratch directory for file/POSIX tests.
///
/// # Arguments
///
/// * `tag` - Short identifier embedded in the scratch directory name.
///
/// # Errors
///
/// Returns an error if directory creation fails.
fn make_scratch_dir(tag: &str) -> Result<PathBuf> {
    let n = S11_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("cg-s11-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Sets in-process environment variable overrides on the global runtime context.
///
/// # Arguments
///
/// * `vars` - Key/value environment variable pairs.
#[expect(
    unsafe_code,
    reason = "Passes valid `&str` byte slices into `coblang_rt_disp_*` C-ABI staging."
)]
fn set_env_overrides(vars: &[(&str, &str)]) {
    with_global_runtime(|rt| {
        rt.initialize_with_env(vec![String::from("stage11")], |_| None);
    });
    for &(k, v) in vars {
        // SAFETY: `k` and `v` are valid UTF-8 string slices.
        unsafe {
            coblang_rt::coblang_rt_disp_begin();
            let _ignored = coblang_rt::coblang_rt_disp_push_raw(k.as_ptr(), k.len());
            let _ignored = coblang_rt::coblang_rt_disp_flush_env(0);
            coblang_rt::coblang_rt_disp_begin();
            let _ignored = coblang_rt::coblang_rt_disp_push_raw(v.as_ptr(), v.len());
            let _ignored = coblang_rt::coblang_rt_disp_flush_env(1);
        }
    }
}

/// RAII guard restoring process working directory on drop.
struct CurrentDirRestoreGuard {
    /// Original working directory captured before `set_current_dir`.
    orig: PathBuf,
}

impl Drop for CurrentDirRestoreGuard {
    /// Restores `self.orig` as the process working directory.
    fn drop(&mut self) {
        let _ignored = std::env::set_current_dir(&self.orig);
    }
}

/// Exercises `POSIX-STAT` with `"Makefile"` both before and after creating `Makefile` in CWD.
///
/// # Arguments
///
/// * `dir` - Scratch directory.
///
/// # Errors
///
/// Returns an error if working-directory or file operations fail.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Passes valid stack buffers to `try_dispatch_builtin_with_meta`."
)]
fn exercise_posix_stat_makefile(dir: &Path) -> Result<()> {
    let orig_cwd = std::env::current_dir()?;
    let _cwd_guard = CurrentDirRestoreGuard { orig: orig_cwd };
    std::env::set_current_dir(dir)?;
    let mut ret4 = [0_u8; 4];
    let mf_name = b"Makefile  \0";
    let mut stat_buf = CobPosixStatBuf::default();
    let stat_sz = size_of::<CobPosixStatBuf>();
    // SAFETY: Valid stack buffers matching sizes passed to `POSIX-STAT`.
    unsafe {
        let _ignored = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-STAT",
            &[
                ret4.as_mut_ptr().addr(),
                mf_name.as_ptr().addr(),
                (&raw mut stat_buf).addr(),
            ],
            &[4, mf_name.len(), stat_sz],
            &[],
        );
        fs::write(dir.join("Makefile"), b"all:\n")?;
        let rc = cob_builtins_abi::try_dispatch_builtin_with_meta(
            "POSIX-STAT",
            &[
                ret4.as_mut_ptr().addr(),
                mf_name.as_ptr().addr(),
                (&raw mut stat_buf).addr(),
            ],
            &[4, mf_name.len(), stat_sz],
            &[],
        );
        assert_eq!(rc, Some(0));
    }
    Ok(())
}

/// No-op callee registered via `register_in_binary_module` that injects edge-case `AnyNumericWriteback` records before returning.
extern "C" fn s11_any_numeric_callee() -> i32 {
    with_c_abi_state(|st| {
        if let Some(f) = st.module_stack.last_mut() {
            let valid_ptr = f.param_ptrs.first().copied().unwrap_or(0);
            f.param_attrs = vec![ScalarParamAttr {
                field_type: COB_TYPE_NUMERIC_BINARY,
                digits: 9,
                scale: 0,
                flags: 0,
            }];
            f.owned_by_val_bufs.push(Box::new(*b"42"));
            f.owned_by_val_bufs.push(Box::new([b'1', 0, b'2']));
            f.any_numeric_writebacks.extend([
                AnyNumericWriteback {
                    param_idx: 99,
                    orig_ptr: valid_ptr,
                    orig_size: 4,
                    buf_idx: 0,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: valid_ptr,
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
                    orig_ptr: valid_ptr,
                    orig_size: 0,
                    buf_idx: 0,
                },
                AnyNumericWriteback {
                    param_idx: 0,
                    orig_ptr: valid_ptr,
                    orig_size: 4,
                    buf_idx: 1,
                },
            ]);
        }
    });
    0
}

/// Invokes `coblang_rt_m13_debug_prepare` with a `0x103`/`0x104`/`0x105` profiling opcode.
///
/// # Arguments
///
/// * `op_code` - Profiling opcode (`0x103`, `0x104`, or `0x105`).
/// * `line_num` - 1-based source line number.
/// * `name_s` - `"<mod>\t<src>"` metadata string.
/// * `cont_s` - `"<sec>\t<par>\t<ent>"` metadata string.
/// * `s1` - Declaration line number.
/// * `s2` - `ProfileNodeKind` code (`0=Module`, `3=Paragraph`, `4=Call`).
/// * `s3` - Auto-flush / fallthrough flag.
#[expect(
    unsafe_code,
    reason = "Forwards valid `&str` slices to `coblang_rt_m13_debug_prepare`."
)]
fn m13_prof_op(
    op_code: i32,
    line_num: i32,
    name_s: &str,
    cont_s: &str,
    s1: i64,
    s2: i64,
    s3: i64,
) -> i32 {
    // SAFETY: `name_s` and `cont_s` are valid readable UTF-8 slices; `dbg_ptr` is unused for `0x1xx` opcodes.
    unsafe {
        coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            line_num,
            name_s.as_ptr(),
            name_s.len(),
            op_code,
            s1,
            s2,
            s3,
            cont_s.as_ptr(),
            cont_s.len(),
        )
    }
}

/// Builds a sequential [`FileConnectorWireSpec`] with the given `slot_id`, `file_name`, `assign`, and `dialect`.
///
/// # Arguments
///
/// * `slot_id` - Per-connector slot ID.
/// * `file_name` - COBOL `SELECT` file name.
/// * `assign` - [`WireAssignKind`] path binding.
/// * `dialect` - [`FileDialectProfile`] dialect.
/// * `lock_mode` - [`HirFileLockMode`] setting.
fn build_seq_spec(
    slot_id: u32,
    file_name: &str,
    assign: WireAssignKind,
    dialect: FileDialectProfile,
    lock_mode: HirFileLockMode,
) -> Vec<u8> {
    let spec = FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: 90,
            owner_fc: slot_id,
        },
        file_name: String::from(file_name),
        organization: HirFileOrganization::LineSequential,
        access_mode: HirFileAccessMode::Sequential,
        optionality: HirFileOptionality::Required,
        assign,
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 8,
        max_record_bytes: 8,
        relative_key_digits: 0,
        lock_mode,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: Vec::new(),
        alternate_keys: Vec::new(),
    };
    let ext = FileConnectorWireExt {
        dialect,
        dyn_storage: DynamicAssignStorageKind::None,
        dyn_var_name: None,
        primary_apply_collation: false,
        alt_apply_collation: Vec::new(),
        has_source_location: true,
    };
    encode_file_connector_spec_with_ext(&spec, &ext)
}

/// Builds an indexed [`FileConnectorWireSpec`] with optional per-key collation overrides.
///
/// # Arguments
///
/// * `slot_id` - Per-connector slot ID.
/// * `file_name` - COBOL `SELECT` file name.
/// * `path` - Physical file path.
/// * `dialect` - [`FileDialectProfile`] dialect.
/// * `with_bin_orders` - Whether to attach binary LE/BE key numeric orderings.
fn build_indexed_spec(
    slot_id: u32,
    file_name: &str,
    path: &Path,
    dialect: FileDialectProfile,
    with_bin_orders: bool,
) -> Vec<u8> {
    let spec = FileConnectorWireSpec {
        identity: WireConnectorIdentity::UnitOwned {
            owner_unit: 91,
            owner_fc: slot_id,
        },
        file_name: String::from(file_name),
        organization: HirFileOrganization::Indexed,
        access_mode: HirFileAccessMode::Dynamic,
        optionality: HirFileOptionality::Required,
        assign: WireAssignKind::Literal(path.to_string_lossy().into_owned()),
        record_format: HirRecordFormat::Fixed,
        min_record_bytes: 16,
        max_record_bytes: 16,
        relative_key_digits: 0,
        lock_mode: HirFileLockMode::Manual,
        sharing_mode: None,
        padding_byte: b' ',
        print_mode: HirPrintAdvancingMode::RawBinary,
        collating_ranks: None,
        primary_key_segments: vec![HirKeySegment {
            offset: 0,
            length: 4,
        }],
        alternate_keys: vec![
            WireAltKey {
                segments: vec![HirKeySegment {
                    offset: 4,
                    length: 4,
                }],
                duplicates: HirDuplicateKeyPolicy::WithDuplicates,
                suppression: None::<HirAltKeySuppression>,
            },
            WireAltKey {
                segments: vec![HirKeySegment {
                    offset: 8,
                    length: 4,
                }],
                duplicates: HirDuplicateKeyPolicy::WithDuplicates,
                suppression: None::<HirAltKeySuppression>,
            },
        ],
    };
    let ext = FileConnectorWireExt {
        dialect,
        dyn_storage: DynamicAssignStorageKind::None,
        dyn_var_name: None,
        primary_apply_collation: false,
        alt_apply_collation: vec![false, false],
        has_source_location: false,
    };
    if with_bin_orders {
        encode_file_connector_spec_with_key_col(
            &spec,
            &ext,
            &WireKeyCollationOverride::BinaryUnsignedLe,
            &[
                WireKeyCollationOverride::BinarySignedLe,
                WireKeyCollationOverride::BinarySignedBe,
            ],
        )
    } else {
        encode_file_connector_spec_with_ext(&spec, &ext)
    }
}

/// Exercises `CBL_OC_ROLLBACK` when a dirty committed file is closed and its connector is reopened on a pipe.
///
/// # Arguments
///
/// * `dir` - Scratch directory.
/// * `rec8` - 8-byte record payload.
/// * `st2` - Two-byte `FILE STATUS` slot.
///
/// # Errors
///
/// Returns an error if writing `rb_existing.txt` fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Passes valid spec, record, and status slices to `coblang_rt_file_*`."
)]
fn exercise_rollback_pipe_reopen(dir: &Path, rec8: &[u8; 8], st2: &mut [u8; 2]) -> Result<()> {
    let ex_p = dir.join("rb_existing.txt");
    fs::write(&ex_p, b"INIT0001\n")?;
    set_env_overrides(&[("DD_RBEXS11", &ex_p.to_string_lossy())]);
    let spec_ex = build_seq_spec(
        11,
        "RBEXS11",
        WireAssignKind::EnvOrLiteral(String::from("RBEXS11")),
        FileDialectProfile::MicroFocus,
        HirFileLockMode::Manual,
    );
    // SAFETY: Valid spec, record, and 2-byte status pointers.
    unsafe {
        let _ignored = coblang_rt_file_open(
            spec_ex.as_ptr(),
            spec_ex.len(),
            ptr::null(),
            0,
            3,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            spec_ex.as_ptr(),
            spec_ex.len(),
            rec8.as_ptr(),
            rec8.len(),
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        let _ignored =
            coblang_rt_file_close(spec_ex.as_ptr(), spec_ex.len(), 0, st2.as_mut_ptr(), 0);
        set_env_overrides(&[("DD_RBEXS11", "|cat >/dev/null")]);
        let _ignored = coblang_rt_file_open(
            spec_ex.as_ptr(),
            spec_ex.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
    }
    assert_eq!(CBL_OC_ROLLBACK(), 0);
    // SAFETY: Valid spec and status pointers.
    unsafe {
        let _ignored =
            coblang_rt_file_close(spec_ex.as_ptr(), spec_ex.len(), 0, st2.as_mut_ptr(), 0);
    }
    Ok(())
}

/// Helper exercising armed M13 statement location on fatal `OPEN`, MF bare missing filename, and dual-connector `OPEN INPUT`.
///
/// # Arguments
///
/// * `dir` - Scratch directory.
/// * `st2` - Two-byte `FILE STATUS` slot.
///
/// # Errors
///
/// Returns an error if writing `shared.txt` fails.
#[expect(
    unsafe_code,
    reason = "Passes valid slice pointers to `coblang_rt_m13_set_stmt_loc` and `coblang_rt_file_*`."
)]
fn exercise_fileio_armed_site_and_dual_open(dir: &Path, st2: &mut [u8; 2]) -> Result<()> {
    let spec_mf_bare = build_seq_spec(
        12,
        "MFBARE",
        WireAssignKind::Literal(String::from("nonexistent_s11_mf_bare_file.dat")),
        FileDialectProfile::MicroFocus,
        HirFileLockMode::Default,
    );
    let loc_s = b"S11;MAIN;88\ts11_io.cob";
    let stmt_s = b"OPEN";
    // SAFETY: Valid readable byte slices and valid spec/status pointers.
    unsafe {
        let _ignored =
            coblang_rt_m13_set_stmt_loc(loc_s.as_ptr(), loc_s.len(), stmt_s.as_ptr(), stmt_s.len());
        let _ignored = coblang_rt_file_open(
            spec_mf_bare.as_ptr(),
            spec_mf_bare.len(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            0,
        );
        let _ignored = coblang_rt_file_fatal_abort(spec_mf_bare.as_ptr(), spec_mf_bare.len());
        let _ignored = coblang_rt_file_open(
            spec_mf_bare.as_ptr(),
            spec_mf_bare.len(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
    }

    let shared_p = dir.join("shared.txt");
    fs::write(&shared_p, b"HELLO123\n")?;
    let spec_c1 = build_seq_spec(
        13,
        "SH1",
        WireAssignKind::Literal(shared_p.to_string_lossy().into_owned()),
        FileDialectProfile::GnuStandard,
        HirFileLockMode::Default,
    );
    let spec_c2 = build_seq_spec(
        14,
        "SH2",
        WireAssignKind::Literal(shared_p.to_string_lossy().into_owned()),
        FileDialectProfile::GnuStandard,
        HirFileLockMode::Default,
    );
    // SAFETY: Valid spec and status slices.
    unsafe {
        let _ignored = coblang_rt_file_open(
            spec_c1.as_ptr(),
            spec_c1.len(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_open(
            spec_c2.as_ptr(),
            spec_c2.len(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        let _ignored =
            coblang_rt_file_close(spec_c2.as_ptr(), spec_c2.len(), 0, st2.as_mut_ptr(), 0);
        let _ignored =
            coblang_rt_file_close(spec_c1.as_ptr(), spec_c1.len(), 0, st2.as_mut_ptr(), 0);
    }
    Ok(())
}

/// Exercises `sync_fh_reg_before_open` when `FH--FCD` zeroes `filename_len` and `FH--KEYDEF` contains malformed or out-of-bounds keys.
///
/// # Arguments
///
/// * `dir` - Scratch directory.
/// * `rec` - 16-byte record buffer.
/// * `st2` - Two-byte `FILE STATUS` slot.
#[expect(
    unsafe_code,
    reason = "Mutates heap-pinned `FH--FCD` and `FH--KEYDEF` buffers before `coblang_rt_file_open`."
)]
fn exercise_fh_reg_malformed_and_oob_kdb(dir: &Path, rec: &mut [u8; 16], st2: &mut [u8; 2]) {
    let fh_p1 = dir.join("fh1.dat");
    let spec_fh1 = build_indexed_spec(21, "FHIDX1", &fh_p1, FileDialectProfile::MicroFocus, false);
    // SAFETY: `fcd_ptr` (216 bytes) and `kdb_ptr` (>= 14 bytes) are heap-pinned connector buffers.
    unsafe {
        let fcd_ptr =
            coblang_rt_file_fh_fcd_ptr(spec_fh1.as_ptr(), spec_fh1.len(), rec.as_mut_ptr());
        let kdb_ptr =
            coblang_rt_file_fh_keydef_ptr(spec_fh1.as_ptr(), spec_fh1.len(), rec.as_mut_ptr());
        core::slice::from_raw_parts_mut(fcd_ptr.add(54), 2).copy_from_slice(&0_u16.to_be_bytes());
        core::slice::from_raw_parts_mut(kdb_ptr.add(6), 2).copy_from_slice(&999_u16.to_be_bytes());
        let _ignored = coblang_rt_file_open(
            spec_fh1.as_ptr(),
            spec_fh1.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        let _ignored =
            coblang_rt_file_close(spec_fh1.as_ptr(), spec_fh1.len(), 0, st2.as_mut_ptr(), 0);
    }

    let fh_p2 = dir.join("fh2.dat");
    let spec_fh2 = build_indexed_spec(22, "FHIDX2", &fh_p2, FileDialectProfile::MicroFocus, false);
    // SAFETY: `kdb_ptr` points to a valid 3-key KDB buffer (`14 + 3*16 + 3*10 = 92` bytes).
    unsafe {
        let kdb_ptr =
            coblang_rt_file_fh_keydef_ptr(spec_fh2.as_ptr(), spec_fh2.len(), rec.as_mut_ptr());
        core::slice::from_raw_parts_mut(kdb_ptr.add(64), 4).copy_from_slice(&500_u32.to_be_bytes());
        let _ignored = coblang_rt_file_open(
            spec_fh2.as_ptr(),
            spec_fh2.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        let _ignored =
            coblang_rt_file_close(spec_fh2.as_ptr(), spec_fh2.len(), 0, st2.as_mut_ptr(), 0);
    }
}

/// Helper exercising `EXTFH` close when `fcd.handle_addr` is overwritten with an unmapped handle.
///
/// # Arguments
///
/// * `dir` - Scratch directory.
/// * `rec` - 16-byte record buffer.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Passes a valid 216-byte `FCD3` buffer to `EXTFH`."
)]
fn exercise_extfh_close_handle_mismatch(dir: &Path, rec: &mut [u8; 16]) {
    let ext_p = dir.join("extfh_seq.dat");
    let ext_p_bytes = ext_p.to_string_lossy().into_owned().into_bytes();
    let mut fcd = [0_u8; 216];
    if let Some(s) = fcd.get_mut(4..9) {
        s.copy_from_slice(&[1, 1, 0, 0x80, 0]);
    }
    if let Some(s) = fcd.get_mut(54..56) {
        let nlen = u16::try_from(ext_p_bytes.len()).unwrap_or(0);
        s.copy_from_slice(&nlen.to_be_bytes());
    }
    if let Some(s) = fcd.get_mut(92..96) {
        s.copy_from_slice(&16_u32.to_be_bytes());
    }
    if let Some(s) = fcd.get_mut(96..100) {
        s.copy_from_slice(&16_u32.to_be_bytes());
    }
    if let Some(s) = fcd.get_mut(152..160) {
        s.copy_from_slice(&(rec.as_mut_ptr() as usize as u64).to_ne_bytes());
    }
    if let Some(s) = fcd.get_mut(160..168) {
        s.copy_from_slice(&(ext_p_bytes.as_ptr() as usize as u64).to_ne_bytes());
    }
    let op_open_out = [0xFA_u8, 0x01];
    let op_close = [0xFA_u8, 0x80];
    // SAFETY: `fcd` embeds valid pointers to `rec` and `ext_p_bytes`.
    unsafe {
        let _ignored = EXTFH(op_open_out.as_ptr(), fcd.as_mut_ptr());
        if let Some(h_slot) = fcd.get_mut(144..152) {
            h_slot.copy_from_slice(&999_999_u64.to_ne_bytes());
        }
        let _ignored = EXTFH(op_close.as_ptr(), fcd.as_mut_ptr());
    }
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
}

/// Covers all new `m13_abi` rich `-fdump` opcodes (`\x01PUSH`, `\x01POP`, `\x01FD_OPEN`, `\x01FD_CLOSE`, `\x01FD_STATUS`,
/// `DumpValueSpec` group/subordinate suppression, `slot_id` refresh, and `extra_offset`).
///
/// # Errors
///
/// Returns an error if scratch dump file inspection fails.
#[expect(
    unsafe_code,
    reason = "Passes valid stack buffers into `coblang_rt_m13_debug_prepare`."
)]
/// Helper `exercise_m13_rich_dump_frame_and_fd_blocks`.
///
/// # Arguments
///
/// * `base_dir` - Test `&Path` base dir argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_m13_rich_dump_frame_and_fd_blocks(base_dir: &Path) -> Result<()> {
    use coblang_rt_core::exceptions::DumpValueSpec;

    fs::create_dir_all(base_dir)?;
    let dump_out = base_dir.join("rich_m13.dump");
    // Exercise 0x10A and 0x10B when `dump_modules` is empty:
    assert_eq!(m13_prof_op(0x10A, 1, "M\tf.cob", "\x01PUSH\t", 0, 0, 0), 0);
    // SAFETY: Null destination/value pointers and 1-byte static `"X"` slice are valid for `0x10B`.
    let empty_rc = unsafe {
        coblang_rt_m13_debug_prepare(
            ptr::null_mut(),
            0,
            1,
            b"X".as_ptr(),
            1,
            0x10B,
            1,
            DumpValueSpec::Alphanumeric.to_packed_bits(1),
            1,
            ptr::null(),
            1,
        )
    };
    assert_eq!(empty_rc, 0);

    set_env_overrides(&[
        ("COB_DUMP_FILE", &dump_out.to_string_lossy()),
        ("COB_STACKTRACE", "1"),
    ]);
    assert_eq!(
        m13_prof_op(0x109, 10, "M\tf.cob", "M\tJan 25 2002 12:00:00", 1, 0, 0),
        0
    );
    // POP on empty locations, then LOC + PUSH + inner LOC + POP + unknown ctrl:
    assert_eq!(m13_prof_op(0x10A, 10, "M\tf.cob", "\x01POP\t", 0, 0, 0), 0);
    assert_eq!(
        m13_prof_op(0x10A, 12, "M\tf.cob", "MAIN\tPERFORM", 0, 0, 0),
        0
    );
    assert_eq!(m13_prof_op(0x10A, 12, "M\tf.cob", "\x01PUSH\t", 0, 0, 0), 0);
    assert_eq!(m13_prof_op(0x10A, 20, "M\tf.cob", "SUBP\tMOVE", 0, 0, 0), 0);
    assert_eq!(m13_prof_op(0x10A, 20, "M\tf.cob", "\x01POP\t", 0, 0, 0), 0);
    assert_eq!(m13_prof_op(0x10A, 21, "M\tf.cob", "\x01PUSH\t", 0, 0, 0), 0);
    assert_eq!(m13_prof_op(0x10A, 22, "M\tf.cob", "SUBP\tMOVE", 0, 0, 0), 0);
    // `FALLTHROUGH` while nested inside PERFORM (`locations.len() == 2 > 1`) is a no-op:
    assert_eq!(
        m13_prof_op(0x10A, 22, "M\tf.cob", "\x01FALLTHROUGH\t", 0, 0, 0),
        0
    );
    assert_eq!(m13_prof_op(0x10A, 22, "M\tf.cob", "\x01NOOP\t", 0, 0, 0), 0);
    assert_eq!(
        m13_prof_op(0x10A, 15, "M\tf.cob", "\x01FD_OPEN\tF1", 0, 0, 0),
        0
    );
    assert_eq!(
        m13_prof_op(0x10A, 16, "M\tf.cob", "\x01FD_OPEN\tF2", 0, 0, 0),
        0
    );
    assert_eq!(
        m13_prof_op(0x10A, 17, "M\tf.cob", "\x01FD_CLOSE\tF2", 0, 0, 0),
        0
    );
    assert_eq!(
        m13_prof_op(0x10A, 18, "M\tf.cob", "\x01FD_OPEN\tF3", 0, 0, 0),
        0
    );

    register_rich_m13_test_vars();
    emit_runtime_abort_dump("rich-m13-check");
    let txt = fs::read_to_string(&dump_out)?;
    assert!(txt.contains("FD F1") && txt.contains("FILE STATUS  '00'"));
    assert!(txt.contains("FD F2") && txt.contains("File is CLOSED"));
    assert!(txt.contains("FD F3") && txt.contains("FILE STATUS  '00'"));
    assert!(
        !txt.contains("SKIP-CHILD")
            && txt.contains(">>>> Dump of BAD-G aborted! <<<<")
            && !txt.contains("SKIP-BAD-CHILD-2")
            && txt.contains("BAD-ELEM")
    );
    assert!(txt.contains("IND-77") && txt.contains("'CD'"));
    assert_eq!(m13_prof_op(0x10A, 29, "M\tf.cob", "\x01POP\t", 0, 0, 0), 0);
    assert_eq!(
        m13_prof_op(0x10A, 30, "M\tf.cob", "\x01FALLTHROUGH\t", 0, 0, 0),
        0
    );
    let _ignored = fs::remove_dir_all(base_dir);
    Ok(())
}

/// Helper registering FD status, null/aborted groups, `extra_offset`, and `slot_id` refresh entries on active frame.
#[expect(
    unsafe_code,
    reason = "Passes valid stack slices and sentinel addresses to `coblang_rt_m13_debug_prepare`."
)]
fn register_rich_m13_test_vars() {
    use coblang_rt_core::exceptions::DumpValueSpec;

    let st_bytes: &'static [u8] = b"00";
    let rec_bytes: &'static [u8] = b"ABCD";
    let root_grp_bits = DumpValueSpec::Group.to_packed_bits(1);
    let sub_grp_bits = DumpValueSpec::Group.to_packed_bits(5);
    let ch10_bits = DumpValueSpec::Alphanumeric.to_packed_bits(10);
    let a1_bits = DumpValueSpec::Alphanumeric.to_packed_bits(1);
    let a77_bits = DumpValueSpec::Alphanumeric.to_packed_bits(77);
    let reg = |sec: i64, bits: i64, s3: i64, nm: &[u8], p: *const u8, len: usize| {
        // SAFETY: `nm` is a valid byte slice and `0x10B` only records `p.expose_provenance()` without dereferencing `p`.
        unsafe {
            let _ignored = coblang_rt_m13_debug_prepare(
                ptr::null_mut(),
                0,
                1,
                nm.as_ptr(),
                nm.len(),
                0x10B,
                sec,
                bits,
                s3,
                p,
                len,
            );
        }
    };
    reg(
        0,
        a1_bits,
        0,
        b"\x01FD_STATUS\tF1",
        st_bytes.as_ptr(),
        st_bytes.len(),
    );
    reg(0, a1_bits, 0, b"\x01FD_STATUS\tF2", ptr::null(), 2);
    reg(0, a1_bits, 1, b"F1\tR1\t", rec_bytes.as_ptr(), 2);
    reg(0, a1_bits, 2, b"F1\tR1B\t", rec_bytes.as_ptr(), 2);
    reg(0, root_grp_bits, 11, b"F1\tNULL-F1-G\t", ptr::null(), 4);
    reg(0, a1_bits, 3, b"F2\tR2\t", rec_bytes.as_ptr(), 2);
    reg(0, a1_bits, 4, b"F3\tR3\t", rec_bytes.as_ptr(), 2);
    // Zero `slot_id` item (`slot_id > 0` false branch):
    reg(1, a1_bits, 0, b"\tZERO-SLOT\t", rec_bytes.as_ptr(), 2);
    // Null group + skipped child + 77 item (not skipped!) + aborted group + skipped child + refreshed item with extra_offset=2:
    reg(1, root_grp_bits, 5, b"\tNULL-G\t", ptr::null(), 4);
    reg(1, ch10_bits, 6, b"\tSKIP-CHILD\t", rec_bytes.as_ptr(), 2);
    reg(1, a77_bits, 7, b"IND-77", rec_bytes.as_ptr(), 2);
    reg(
        1,
        sub_grp_bits,
        8,
        b"\tBAD-G\t",
        ptr::with_exposed_provenance::<u8>(0xDEAD_0000),
        4,
    );
    reg(
        1,
        ch10_bits,
        9,
        b"\tSKIP-BAD-CHILD\t",
        rec_bytes.as_ptr(),
        2,
    );
    reg(
        1,
        ch10_bits,
        14,
        b"\tSKIP-BAD-CHILD-2\t",
        rec_bytes.as_ptr(),
        2,
    );
    reg(
        1,
        sub_grp_bits,
        15,
        b"\tBAD-G-EMPTY\t",
        ptr::with_exposed_provenance::<u8>(0xDEAD_0000),
        4,
    );
    reg(
        1,
        a1_bits,
        16,
        b"\tBAD-ELEM\t",
        ptr::with_exposed_provenance::<u8>(0xDEAD_0000),
        2,
    );
    let s3_off2_slot10 = (0x02_i64 << 32) | 0x0A_i64;
    reg(1, a1_bits, s3_off2_slot10, b"\tDYN-X\t1", ptr::null(), 2);
    reg(
        1,
        a1_bits,
        s3_off2_slot10,
        b"\tDYN-X\t1",
        rec_bytes.as_ptr(),
        2,
    );
    // Null group in `WorkingStorage` followed by `LocalStorage` child (`item.section == sk_sec` false branch):
    reg(1, root_grp_bits, 12, b"\tWS-TAIL-NULL\t", ptr::null(), 4);
    reg(2, ch10_bits, 13, b"\tLS-ITEM\t", rec_bytes.as_ptr(), 2);
}

/// Companion C test helper that directly enters a 2-argument COBOL frame without overwriting `cob_call_params`,
/// then enters a second frame after `UNCONSUMED_C_CALLEE_CP` was consumed.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Invokes `coblang_rt_push_call_frame`, `coblang_rt_get_call_param`, and `coblang_rt_pop_call_frame`."
)]
extern "C" fn companion_c_direct_cobol_caller() -> i32 {
    let a = 11_u64;
    let b = 22_u64;
    let meta = [
        (&raw const a).addr() as u64,
        8,
        (&raw const b).addr() as u64,
        8,
    ];
    // First direct entry from C companion: `explicit_cp == stale_c_cp` (`1 == 1`), so 2 params are preserved!
    // SAFETY: Valid 2-entry `meta` (`4` `u64` words) and NUL-terminated target name.
    unsafe {
        let saved = coblang_rt::coblang_rt_push_call_frame(
            ptr::null(),
            c"routine2".as_ptr(),
            2,
            meta.as_ptr(),
        );
        let p1 = coblang_rt_get_call_param(1, ptr::null_mut());
        assert!(!p1.is_null());
        coblang_rt::coblang_rt_pop_call_frame(saved, 0);

        // Now simulate C explicitly setting `cob_call_params = 1` (`UNCONSUMED_C_CALLEE_CP` is now `-1`):
        coblang_rt::cob_lifecycle_abi::cob_call_params.store(1, Ordering::SeqCst);
        let saved2 = coblang_rt::coblang_rt_push_call_frame(
            ptr::null(),
            c"routine2".as_ptr(),
            2,
            meta.as_ptr(),
        );
        let p1_trunc = coblang_rt_get_call_param(1, ptr::null_mut());
        assert!(p1_trunc.is_null());
        coblang_rt::coblang_rt_pop_call_frame(saved2, 0);

        // Negative `cob_call_params != -1` (`-2`) exercises `usize::try_from(explicit_cp)` `Err` branch:
        coblang_rt::cob_lifecycle_abi::cob_call_params.store(-2, Ordering::SeqCst);
        let saved3 = coblang_rt::coblang_rt_push_call_frame(
            ptr::null(),
            c"routine2".as_ptr(),
            2,
            meta.as_ptr(),
        );
        let p1_neg = coblang_rt_get_call_param(1, ptr::null_mut());
        assert!(!p1_neg.is_null());
        coblang_rt::coblang_rt_pop_call_frame(saved3, 0);
    }
    0
}

/// Covers `UNCONSUMED_C_CALLEE_CP` preservation vs explicit `cob_call_params` truncation across companion C calls.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[expect(
    unsafe_code,
    reason = "Registers in-binary `CompanionC` function and invokes `cob_call` with 1 argument."
)]
fn exercise_companion_c_unconsumed_call_params() {
    register_in_binary_module(
        "s11_comp_c_one_param",
        ResolvedEntrySymbol::from_fn(companion_c_direct_cobol_caller),
    );
    let mut arg0 = [0_u8; 4];
    let mut ptrs: [*mut c_void; 1] = [arg0.as_mut_ptr().cast::<c_void>()];
    // SAFETY: Valid NUL-terminated symbol name and 1-element `ptrs` array.
    let rc = unsafe { cob_call(c"s11_comp_c_one_param".as_ptr(), 1, ptrs.as_mut_ptr()) };
    assert_eq!(rc, 0);
}

/// Mock [`std::io::BufRead`] yielding a fixed list of byte chunks before failing with `BrokenPipe`.
struct ChunkThenFailBufRead {
    /// Queued byte chunks returned sequentially before raising an I/O error.
    chunks: std::collections::VecDeque<Vec<u8>>,
    /// Active chunk byte buffer.
    cur: Vec<u8>,
    /// Read offset inside `cur`.
    pos: usize,
}

impl ChunkThenFailBufRead {
    /// Creates a [`ChunkThenFailBufRead`] yielding `lines` before failing on the next read.
    ///
    /// # Arguments
    ///
    /// * `lines` - Byte slices yielded in order before returning `ErrorKind::BrokenPipe`.
    fn new(lines: &[&[u8]]) -> Self {
        Self {
            chunks: lines.iter().map(|s| s.to_vec()).collect(),
            cur: Vec::new(),
            pos: 0,
        }
    }
}

impl std::io::Read for ChunkThenFailBufRead {
    /// Copies bytes from the current queued chunk or returns `BrokenPipe` when exhausted.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination read buffer.
    ///
    /// # Errors
    ///
    /// Returns `ErrorKind::BrokenPipe` once all queued chunks have been consumed.
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let avail = std::io::BufRead::fill_buf(self)?;
        let n = avail.len().min(buf.len());
        if let (Some(dst), Some(src)) = (buf.get_mut(..n), avail.get(..n)) {
            dst.copy_from_slice(src);
        }
        std::io::BufRead::consume(self, n);
        Ok(n)
    }
}

impl std::io::BufRead for ChunkThenFailBufRead {
    /// Returns the buffered remainder of `cur`, popping the next chunk or failing when empty.
    ///
    /// # Errors
    ///
    /// Returns `ErrorKind::BrokenPipe` once `chunks` is empty.
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.pos >= self.cur.len() {
            if let Some(next) = self.chunks.pop_front() {
                self.cur = next;
                self.pos = 0;
            } else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "simulated console read failure",
                ));
            }
        }
        Ok(self.cur.get(self.pos..).unwrap_or(&[]))
    }

    /// Advances `self.pos` by `amt` bytes.
    ///
    /// # Arguments
    ///
    /// * `amt` - Number of buffered bytes consumed.
    fn consume(&mut self, amt: usize) {
        self.pos = self.pos.saturating_add(amt);
    }
}
