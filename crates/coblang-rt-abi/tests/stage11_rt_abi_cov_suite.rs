//! Stage 11 gap-closure coverage suite for `coblang-rt-abi` (`cob_builtins_abi`, `cob_lifecycle_abi`,
//! `fileio_abi`, `m12_abi`, and `m13_abi`).

use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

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

/// Process-wide mutex serializing global runtime mutations across all tests in this binary.
static S11_LOCK: Mutex<()> = Mutex::new(());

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
            let _ = coblang_rt::coblang_rt_disp_push_raw(k.as_ptr(), k.len());
            let _ = coblang_rt::coblang_rt_disp_flush_env(0);
            coblang_rt::coblang_rt_disp_begin();
            let _ = coblang_rt::coblang_rt_disp_push_raw(v.as_ptr(), v.len());
            let _ = coblang_rt::coblang_rt_disp_flush_env(1);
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
        let _ = std::env::set_current_dir(&self.orig);
    }
}

/// Covers `CBL_OPEN_FILE`, `CBL_CREATE_FILE`, `CBL_DELETE_FILE` non-`NotFound` vs `hint > 0` branches and `POSIX-STAT` existing `Makefile`.
///
/// # Errors
///
/// Returns an error if scratch directory setup fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Invokes exported `CBL_*` and `try_dispatch_builtin_with_meta` with valid buffers."
)]
fn cob_builtins_cbl_file_hint_errors_and_posix_stat_makefile() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("builtins")?;
    let mut dir_c = dir.to_string_lossy().into_owned().into_bytes();
    dir_c.push(0);
    let missing_file = dir.join("no_such_dir").join("missing.dat");
    let missing_bytes = missing_file.to_string_lossy().into_owned().into_bytes();

    let mut handle = [0_u8; 4];
    let mode_rw: u8 = 2;
    // Non-NotFound (`IsADirectory`) with `hint == 0`:
    // SAFETY: Valid NUL-terminated `dir_c`, 1-byte `mode_rw`, and 4-byte `handle`.
    unsafe {
        assert_eq!(
            CBL_OPEN_FILE(
                dir_c.as_ptr(),
                &raw const mode_rw,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            35
        );
        assert_eq!(
            CBL_CREATE_FILE(
                dir_c.as_ptr(),
                &raw const mode_rw,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            30
        );
        assert_eq!(CBL_DELETE_FILE(dir_c.as_ptr()), -1);
    }

    // `NotFound` with `hint > 0` on active module frame:
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            param_ptrs: vec![missing_bytes.as_ptr() as usize],
            param_sizes: vec![missing_bytes.len()],
            ..ActiveModuleFrame::default()
        });
    });
    // SAFETY: `missing_bytes` has length matching `param_sizes[0]`.
    unsafe {
        assert_eq!(
            CBL_OPEN_FILE(
                missing_bytes.as_ptr(),
                &raw const mode_rw,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            0x0d39
        );
        assert_eq!(
            CBL_CREATE_FILE(
                missing_bytes.as_ptr(),
                &raw const mode_rw,
                ptr::null(),
                ptr::null(),
                handle.as_mut_ptr()
            ),
            35
        );
        assert_eq!(CBL_DELETE_FILE(missing_bytes.as_ptr()), 0x0d39);
    }
    with_c_abi_state(|st| {
        st.module_stack.clear();
    });

    exercise_posix_stat_makefile(&dir)?;
    let _ = fs::remove_dir_all(&dir);
    Ok(())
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
        let _ = cob_builtins_abi::try_dispatch_builtin_with_meta(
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

/// Covers cached `ANY NUMERIC` resolution (`-7` control op) and defensive `sync_any_numeric_writebacks` guards.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises `coblang_rt_get_call_param(-7)` and `cob_call` writeback cleanup with valid stack slots."
)]
fn cob_lifecycle_any_numeric_cache_and_writeback_guards() {
    let _g = acquire_clean_guard();
    let mut caller_num: i32 = 1234;
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            param_ptrs: vec![(&raw mut caller_num) as usize],
            param_sizes: vec![4],
            param_attrs: vec![ScalarParamAttr {
                field_type: COB_TYPE_NUMERIC_BINARY,
                digits: 9,
                scale: 0,
                flags: 0,
            }],
            param_constants: vec![0],
            ..ActiveModuleFrame::default()
        });
    });

    let neg7 = (-7_isize).cast_unsigned();
    let mut pkt = [0_usize, 0_usize];
    // SAFETY: `pkt` is a valid `[usize; 2]` control packet for `-7`.
    let p1 = unsafe { coblang_rt_get_call_param(neg7, pkt.as_mut_ptr()) };
    let mut pkt2 = [0_usize, 0_usize];
    // SAFETY: `pkt2` is a valid `[usize; 2]` control packet for `-7`.
    let p2 = unsafe { coblang_rt_get_call_param(neg7, pkt2.as_mut_ptr()) };
    assert_eq!(p1, p2);
    assert!(!p1.is_null());

    with_c_abi_state(|st| {
        if let Some(f) = st.module_stack.last_mut() {
            f.param_ptrs = vec![(&raw mut caller_num) as usize];
            f.param_sizes = vec![4];
            f.owned_by_val_bufs.clear();
            f.any_numeric_writebacks = vec![AnyNumericWriteback {
                param_idx: 0,
                orig_ptr: (&raw mut caller_num) as usize,
                orig_size: 4,
                buf_idx: 77,
            }];
        }
    });
    let mut pkt3 = [0_usize, 0_usize];
    // SAFETY: `pkt3` is a valid `[usize; 2]` control packet for `-7`.
    let p3 = unsafe { coblang_rt_get_call_param(neg7, pkt3.as_mut_ptr()) };
    assert!(!p3.is_null());
    with_c_abi_state(|st| {
        st.module_stack.clear();
    });

    register_in_binary_module(
        "S11_ANYNUM_WB",
        ResolvedEntrySymbol::from_fn(s11_any_numeric_callee),
    );
    let mut argv: [*mut c_void; 1] = [(&raw mut caller_num).cast::<c_void>()];
    // SAFETY: `"S11_ANYNUM_WB\0"` is registered and `argv` references `caller_num`.
    let rc = unsafe { cob_call(c"S11_ANYNUM_WB".as_ptr(), 1, argv.as_mut_ptr()) };
    assert_eq!(rc, 0);
}

/// Covers `m12_abi` National UTF-16BE (`cat_code == 4`) inside `ActiveSeriesCollector::Bytes` and `MAX` over `BytesSlice`.
#[test]
#[expect(
    unsafe_code,
    reason = "Passes valid stack UTF-16BE slices and output pointers to `coblang_rt_m12_*`."
)]
fn m12_national_bytes_series_and_alpha_slice_max() {
    let _g = acquire_clean_guard();
    let _ = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
    let _ = coblang_rt_m12_series_begin(0);
    let nat_a = [0x00_u8, b'A'];
    let nat_c = [0x00_u8, b'C'];
    let mut out_ptr: *const u8 = ptr::NonNull::<u8>::dangling().as_ptr();
    let mut out_len: i64 = 0;
    // SAFETY: `nat_a`, `nat_c`, `out_ptr`, and `out_len` are valid stack buffers.
    unsafe {
        let _ = coblang_rt_m12_push_bytes_arg(nat_a.as_ptr(), nat_a.len(), 4);
        let _ = coblang_rt_m12_push_bytes_arg(nat_c.as_ptr(), nat_c.len(), 4);
        let _ = coblang_rt_m12_series_end();
        assert_eq!(
            coblang_rt_m12_eval_bytes(&raw mut out_ptr, &raw mut out_len),
            0
        );
        let out = core::slice::from_raw_parts(out_ptr, usize::try_from(out_len).unwrap_or(0));
        assert_eq!(out, &[b'C', 0x00]);
    }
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

/// Covers all `s3 == 3` and `prev_para` module-leave guard branches in `m13_abi::handle_m13_prof_control_op`.
///
/// # Errors
///
/// Returns an error if scratch directory creation fails.
#[test]
fn m13_prof_module_leave_guards_and_prev_para_combinations() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("m13prof")?;
    let csv_path = dir.join("prof_out.csv");
    set_env_overrides(&[
        ("COB_PROF_ENABLE", "1"),
        ("COB_PROF_FILE", &csv_path.to_string_lossy()),
    ]);

    assert_eq!(m13_prof_op(0x104, 10, "M1\tm1.cob", "\t\t", 1, 0, 3), 0);

    let _ = m13_prof_op(0x103, 12, "M1\tm1.cob", "\t\tSUB", 12, 4, 0);
    assert_eq!(m13_prof_op(0x104, 15, "M1\tm1.cob", "\t\t", 1, 0, 3), 0);
    assert_eq!(m13_prof_op(0x104, 16, "M2\tm2.cob", "\t\t", 1, 0, 3), 0);
    let _ = m13_prof_op(0x104, 17, "M1\tm1.cob", "\t\tSUB", 12, 4, 0);

    let _ = m13_prof_op(0x103, 1, "M1\tm1.cob", "\t\t", 1, 0, 0);
    let _ = m13_prof_op(0x103, 20, "M1\tm1.cob", "\tP1\t", 20, 3, 0);
    let _ = m13_prof_op(0x103, 40, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ = m13_prof_op(0x104, 50, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    assert_eq!(m13_prof_op(0x104, 50, "M1\tm1.cob", "\t\t", 1, 0, 3), 0);

    let _ = m13_prof_op(0x103, 40, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ = m13_prof_op(0x104, 51, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ = m13_prof_op(0x104, 51, "OTHER\tm2.cob", "\t\t", 1, 0, 1);

    let _ = m13_prof_op(0x103, 1, "M1\tm1.cob", "\t\t", 1, 0, 0);
    let _ = m13_prof_op(0x103, 40, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ = m13_prof_op(0x104, 52, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ = m13_prof_op(0x104, 99, "M1\tm1.cob", "\t\t", 1, 0, 1);

    let _ = m13_prof_op(0x103, 1, "OTHER\tm2.cob", "\t\t", 1, 0, 0);
    let _ = m13_prof_op(0x103, 58, "M1\tm1.cob", "\tP3\t", 58, 3, 0);
    let _ = m13_prof_op(0x104, 60, "M1\tm1.cob", "\tP3\t", 58, 3, 0);
    let _ = m13_prof_op(0x104, 60, "M1\tm1.cob", "\t\t", 1, 0, 1);

    let _ = m13_prof_op(0x105, 70, "M1\tm1.cob", "\t\t", 0, 0, 0);
    let _ = fs::remove_dir_all(&dir);
    Ok(())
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

/// Covers `fileio_abi` rollback edge cases, armed M13 I/O site, dual-connector open, MF bare path status, and internal pipe fallback.
///
/// # Errors
///
/// Returns an error if scratch file operations fail.
#[test]
#[expect(
    unsafe_code,
    reason = "Invokes exported `coblang_rt_file_*` and `CBL_OC_ROLLBACK` C-ABI functions with valid slices."
)]
fn fileio_rollback_armed_site_dual_open_and_mf_bare_path() -> Result<()> {
    let _g = acquire_clean_guard();
    test_support::exercise_internal_fallbacks("");
    let dir = make_scratch_dir("fileio1")?;

    let new_p = dir.join("rb_new.txt");
    let spec_new = build_seq_spec(
        10,
        "RBNEW",
        WireAssignKind::Literal(new_p.to_string_lossy().into_owned()),
        FileDialectProfile::MicroFocus,
        HirFileLockMode::Manual,
    );
    let mut st2 = [b'0'; 2];
    let rec8 = *b"REC00001";
    // SAFETY: Valid spec, record, and 2-byte status pointers.
    unsafe {
        let _ = coblang_rt_file_open(
            spec_new.as_ptr(),
            spec_new.len(),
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
        let _ = fs::remove_file(&new_p);
        let _ = CBL_OC_COMMIT();
        let _ = coblang_rt_file_write(
            spec_new.as_ptr(),
            spec_new.len(),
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
        let _ = coblang_rt_file_close(spec_new.as_ptr(), spec_new.len(), 0, st2.as_mut_ptr(), 0);
    }
    assert_eq!(CBL_OC_ROLLBACK(), 0);

    exercise_rollback_pipe_reopen(&dir, &rec8, &mut st2)?;
    exercise_fileio_armed_site_and_dual_open(&dir, &mut st2)?;
    let _ = fs::remove_dir_all(&dir);
    Ok(())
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
        let _ = coblang_rt_file_open(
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
        let _ = coblang_rt_file_write(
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
        let _ = coblang_rt_file_close(spec_ex.as_ptr(), spec_ex.len(), 0, st2.as_mut_ptr(), 0);
        set_env_overrides(&[("DD_RBEXS11", "|cat >/dev/null")]);
        let _ = coblang_rt_file_open(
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
        let _ = coblang_rt_file_close(spec_ex.as_ptr(), spec_ex.len(), 0, st2.as_mut_ptr(), 0);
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
        let _ =
            coblang_rt_m13_set_stmt_loc(loc_s.as_ptr(), loc_s.len(), stmt_s.as_ptr(), stmt_s.len());
        let _ = coblang_rt_file_open(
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
        let _ = coblang_rt_file_fatal_abort(spec_mf_bare.as_ptr(), spec_mf_bare.len());
        let _ = coblang_rt_file_open(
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
        let _ = coblang_rt_file_open(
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
        let _ = coblang_rt_file_open(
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
        let _ = coblang_rt_file_close(spec_c2.as_ptr(), spec_c2.len(), 0, st2.as_mut_ptr(), 0);
        let _ = coblang_rt_file_close(spec_c1.as_ptr(), spec_c1.len(), 0, st2.as_mut_ptr(), 0);
    }
    Ok(())
}

/// Covers `FH--FCD` / `FH--KEYDEF` pre-open sync fallbacks, binary key collations, non-MF indexed `REWRITE` `"23"`, and `EXTFH` close handle mismatch.
///
/// # Errors
///
/// Returns an error if scratch directory setup fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests exported `coblang_rt_file_fh_*` and `EXTFH` C-ABI functions with pinned FCD3/KDB buffers."
)]
fn fileio_fh_reg_sync_binary_key_orders_gnu_rewrite23_and_extfh_close() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("fileio2")?;
    let mut rec = [b' '; 16];
    let mut st2 = [b'0'; 2];

    let idx_p = dir.join("gnu_idx.dat");
    let spec_bin = build_indexed_spec(20, "GNUIDX", &idx_p, FileDialectProfile::GnuStandard, true);
    // SAFETY: Valid spec, record, and 2-byte status pointers.
    unsafe {
        let _ = coblang_rt_file_open(
            spec_bin.as_ptr(),
            spec_bin.len(),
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
        let _ = coblang_rt_file_close(spec_bin.as_ptr(), spec_bin.len(), 0, st2.as_mut_ptr(), 0);
        let _ = coblang_rt_file_open(
            spec_bin.as_ptr(),
            spec_bin.len(),
            ptr::null(),
            0,
            2,
            0,
            0,
            0,
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        rec.copy_from_slice(b"NOPE00010002    ");
        let _ = coblang_rt_file_rewrite(
            spec_bin.as_ptr(),
            spec_bin.len(),
            rec.as_ptr(),
            rec.len(),
            0,
            0,
            st2.as_mut_ptr(),
            0,
        );
        assert_eq!(&st2, b"23");
        let _ = coblang_rt_file_close(spec_bin.as_ptr(), spec_bin.len(), 0, st2.as_mut_ptr(), 0);
    }

    exercise_fh_reg_malformed_and_oob_kdb(&dir, &mut rec, &mut st2);
    exercise_extfh_close_handle_mismatch(&dir, &mut rec);
    let _ = fs::remove_dir_all(&dir);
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
        let _ = coblang_rt_file_open(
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
        let _ = coblang_rt_file_close(spec_fh1.as_ptr(), spec_fh1.len(), 0, st2.as_mut_ptr(), 0);
    }

    let fh_p2 = dir.join("fh2.dat");
    let spec_fh2 = build_indexed_spec(22, "FHIDX2", &fh_p2, FileDialectProfile::MicroFocus, false);
    // SAFETY: `kdb_ptr` points to a valid 3-key KDB buffer (`14 + 3*16 + 3*10 = 92` bytes).
    unsafe {
        let kdb_ptr =
            coblang_rt_file_fh_keydef_ptr(spec_fh2.as_ptr(), spec_fh2.len(), rec.as_mut_ptr());
        core::slice::from_raw_parts_mut(kdb_ptr.add(64), 4).copy_from_slice(&500_u32.to_be_bytes());
        let _ = coblang_rt_file_open(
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
        let _ = coblang_rt_file_close(spec_fh2.as_ptr(), spec_fh2.len(), 0, st2.as_mut_ptr(), 0);
    }
}

/// Helper exercising `EXTFH` close when `fcd.handle_addr` is overwritten with an unmapped handle.
///
/// # Arguments
///
/// * `dir` - Scratch directory.
/// * `rec` - 16-byte record buffer.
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
        let _ = EXTFH(op_open_out.as_ptr(), fcd.as_mut_ptr());
        if let Some(h_slot) = fcd.get_mut(144..152) {
            h_slot.copy_from_slice(&999_999_u64.to_ne_bytes());
        }
        let _ = EXTFH(op_close.as_ptr(), fcd.as_mut_ptr());
    }
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
}

/// Covers `field_abi::coblang_rt_move_desc` equal-length non-overlapping copy and `m13_abi` armed line parse,
/// dump file without stacktrace, and unset `COB_SET_TRACE` branches.
///
/// # Errors
///
/// Returns an error if scratch directory setup fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Passes valid stack slices to `coblang_rt_move_desc` and `coblang_rt_m13_set_stmt_loc`."
)]
fn field_abi_equal_len_move_and_m13_dump_trace_edges() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("field_m13")?;
    let alpha4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let src = *b"ABCD";
    let mut dst = [0_u8; 4];
    // SAFETY: `src`, `dst`, and `alpha4` are valid non-overlapping buffers.
    let mv_rc = unsafe {
        coblang_rt_move_desc(
            1,
            src.as_ptr(),
            src.len(),
            ptr::null(),
            0,
            dst.as_mut_ptr(),
            dst.len(),
            alpha4.as_ptr(),
            alpha4.len(),
        )
    };
    assert_eq!(mv_rc, 0);
    assert_eq!(&dst, b"ABCD");

    let bad_loc = b"M;P;BADLINE\tsrc.cob";
    // SAFETY: Valid UTF-8 byte slices.
    unsafe {
        let _ = coblang_rt_m13_set_stmt_loc(bad_loc.as_ptr(), bad_loc.len(), b"MOVE".as_ptr(), 4);
    }
    assert_eq!(current_armed_source_and_line(), None);

    let dump_file = dir.join("abort_dump.txt");
    set_env_overrides(&[
        ("COB_DUMP_FILE", &dump_file.to_string_lossy()),
        ("COB_STACKTRACE", "0"),
    ]);
    emit_runtime_abort_dump("s11-no-stderr-stacktrace");
    assert!(dump_file.exists());

    set_env_overrides(&[]);
    assert_eq!(m13_prof_op(0x106, 1, "m.cob\tM", "", 2, 0, 0), 0);

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
