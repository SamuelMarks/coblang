//! Stage 11 gap-closure coverage suite for `coblang-rt-abi` (`cob_builtins_abi`, `cob_lifecycle_abi`,
//! `field_abi`, `fileio_abi`, `m10_abi`, `m12_abi`, and `m13_abi`).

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

/// Covers `CBL_OPEN_FILE`, `CBL_CREATE_FILE`, `CBL_DELETE_FILE` non-`NotFound` vs `hint > 0` branches and `POSIX-STAT` existing `Makefile`.
///
/// # Errors
///
/// Returns an error if scratch directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
    let _ignored = fs::remove_dir_all(&dir);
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

/// Covers cached `ANY NUMERIC` resolution (`-7` control op) and defensive `sync_any_numeric_writebacks` guards.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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

    let neg7 = (-7_i64).cast_unsigned();
    let mut pkt = [0_u64, 0_u64];
    // SAFETY: `pkt` is a valid `[u64; 2]` control packet for `-7`.
    let p1 = unsafe { coblang_rt_get_call_param(neg7, pkt.as_mut_ptr()) };
    let mut pkt2 = [0_u64, 0_u64];
    // SAFETY: `pkt2` is a valid `[u64; 2]` control packet for `-7`.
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
    let mut pkt3 = [0_u64, 0_u64];
    // SAFETY: `pkt3` is a valid `[u64; 2]` control packet for `-7`.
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
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Passes valid stack UTF-16BE slices and output pointers to `coblang_rt_m12_*`."
)]
fn m12_national_bytes_series_and_alpha_slice_max() {
    let _g = acquire_clean_guard();
    let _ignored = coblang_rt_m12_begin(i32::from(IntrinsicId::Max.to_abi_code()), 0);
    let _ignored = coblang_rt_m12_series_begin(0);
    let nat_a = [0x00_u8, b'A'];
    let nat_c = [0x00_u8, b'C'];
    let mut out_ptr: *const u8 = ptr::NonNull::<u8>::dangling().as_ptr();
    let mut out_len: i64 = 0;
    // SAFETY: `nat_a`, `nat_c`, `out_ptr`, and `out_len` are valid stack buffers.
    unsafe {
        let _ignored = coblang_rt_m12_push_bytes_arg(nat_a.as_ptr(), nat_a.len(), 4);
        let _ignored = coblang_rt_m12_push_bytes_arg(nat_c.as_ptr(), nat_c.len(), 4);
        let _ignored = coblang_rt_m12_series_end();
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
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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

    let _ignored = m13_prof_op(0x103, 12, "M1\tm1.cob", "\t\tSUB", 12, 4, 0);
    assert_eq!(m13_prof_op(0x104, 15, "M1\tm1.cob", "\t\t", 1, 0, 3), 0);
    assert_eq!(m13_prof_op(0x104, 16, "M2\tm2.cob", "\t\t", 1, 0, 3), 0);
    let _ignored = m13_prof_op(0x104, 17, "M1\tm1.cob", "\t\tSUB", 12, 4, 0);

    let _ignored = m13_prof_op(0x103, 1, "M1\tm1.cob", "\t\t", 1, 0, 0);
    let _ignored = m13_prof_op(0x103, 20, "M1\tm1.cob", "\tP1\t", 20, 3, 0);
    let _ignored = m13_prof_op(0x103, 40, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ignored = m13_prof_op(0x104, 50, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    assert_eq!(m13_prof_op(0x104, 50, "M1\tm1.cob", "\t\t", 1, 0, 3), 0);

    let _ignored = m13_prof_op(0x103, 40, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ignored = m13_prof_op(0x104, 51, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ignored = m13_prof_op(0x104, 51, "OTHER\tm2.cob", "\t\t", 1, 0, 1);

    let _ignored = m13_prof_op(0x103, 1, "M1\tm1.cob", "\t\t", 1, 0, 0);
    let _ignored = m13_prof_op(0x103, 40, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ignored = m13_prof_op(0x104, 52, "M1\tm1.cob", "\tP2\t", 40, 3, 0);
    let _ignored = m13_prof_op(0x104, 99, "M1\tm1.cob", "\t\t", 1, 0, 1);

    let _ignored = m13_prof_op(0x103, 1, "OTHER\tm2.cob", "\t\t", 1, 0, 0);
    let _ignored = m13_prof_op(0x103, 58, "M1\tm1.cob", "\tP3\t", 58, 3, 0);
    let _ignored = m13_prof_op(0x104, 60, "M1\tm1.cob", "\tP3\t", 58, 3, 0);
    let _ignored = m13_prof_op(0x104, 60, "M1\tm1.cob", "\t\t", 1, 0, 1);

    let _ignored = m13_prof_op(0x105, 70, "M1\tm1.cob", "\t\t", 0, 0, 0);
    let _ignored = fs::remove_dir_all(&dir);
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
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
        let _ignored = coblang_rt_file_open(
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
        let _ignored = fs::remove_file(&new_p);
        let _ignored = CBL_OC_COMMIT();
        let _ignored = coblang_rt_file_write(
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
        let _ignored =
            coblang_rt_file_close(spec_new.as_ptr(), spec_new.len(), 0, st2.as_mut_ptr(), 0);
    }
    assert_eq!(CBL_OC_ROLLBACK(), 0);

    exercise_rollback_pipe_reopen(&dir, &rec8, &mut st2)?;
    exercise_fileio_armed_site_and_dual_open(&dir, &mut st2)?;
    let _ignored = fs::remove_dir_all(&dir);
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

/// Covers `FH--FCD` / `FH--KEYDEF` pre-open sync fallbacks, binary key collations, non-MF indexed `REWRITE` `"23"`, and `EXTFH` close handle mismatch.
///
/// # Errors
///
/// Returns an error if scratch directory setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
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
        let _ignored = coblang_rt_file_open(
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
        let _ignored =
            coblang_rt_file_close(spec_bin.as_ptr(), spec_bin.len(), 0, st2.as_mut_ptr(), 0);
        let _ignored = coblang_rt_file_open(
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
        let _ignored = coblang_rt_file_rewrite(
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
        let _ignored =
            coblang_rt_file_close(spec_bin.as_ptr(), spec_bin.len(), 0, st2.as_mut_ptr(), 0);
    }

    exercise_fh_reg_malformed_and_oob_kdb(&dir, &mut rec, &mut st2);
    exercise_extfh_close_handle_mismatch(&dir, &mut rec);
    let _ignored = fs::remove_dir_all(&dir);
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

/// Closes the remaining branches in `field_abi::coblang_rt_move_desc` (equal-length non-empty ASCII alpha fast path)
///
/// and `m13_abi` (non-numeric statement line, file dump with `COB_STACKTRACE=0`, and `0x106` trace toggle without `COB_SET_TRACE`).
///
/// # Errors
///
/// Returns an error if scratch directory creation fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Passes valid stack slices to `coblang_rt_move_desc` and `coblang_rt_m13_set_stmt_loc`."
)]
fn field_abi_and_m13_remaining_branch_closure() -> Result<()> {
    let _g = acquire_clean_guard();
    let dir = make_scratch_dir("m13rem")?;
    let alpha4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let src = *b"ABCD";
    let mut dst = [0_u8; 4];
    // SAFETY: `src`, `dst`, and `alpha4` are valid non-overlapping stack slices.
    unsafe {
        assert_eq!(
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
            ),
            0
        );
    }
    assert_eq!(&dst, b"ABCD");

    let bad_loc = b"M;P;NOTANUM\tsrc.cob";
    // SAFETY: Valid UTF-8 slices passed to `coblang_rt_m13_set_stmt_loc`.
    unsafe {
        let _ignored =
            coblang_rt_m13_set_stmt_loc(bad_loc.as_ptr(), bad_loc.len(), b"MOVE".as_ptr(), 4);
    }
    assert_eq!(current_armed_source_and_line(), None);

    assert_eq!(
        m13_prof_op(0x109, 1, "DMPMOD\ts11.cob", "DMPMOD\tJan 01", 1, 0, 0),
        0
    );
    let dump_file = dir.join("abort_no_st.dump");
    set_env_overrides(&[
        ("COB_DUMP_FILE", &dump_file.to_string_lossy()),
        ("COB_STACKTRACE", "0"),
    ]);
    assert_eq!(
        m13_prof_op(0x109, 1, "M\ts11.cob", "M\tJan 25 2002 12:00:00", 1, 0, 0),
        0
    );
    emit_runtime_abort_dump("s11-file-dump-no-stacktrace");
    assert_eq!(m13_prof_op(0x10C, 1, "M\ts11.cob", "", 0, 0, 0), 0);
    assert!(dump_file.exists());
    assert!(dump_file.exists());
    assert_eq!(m13_prof_op(0x10C, 1, "DMPMOD\ts11.cob", "", 0, 0, 0), 0);

    set_env_overrides(&[]);
    assert_eq!(m13_prof_op(0x106, 1, "m.cob\tM", "", 2, 0, 0), 0);
    let _ignored = fs::remove_dir_all(&dir);
    exercise_companion_c_unconsumed_call_params();
    exercise_m13_rich_dump_frame_and_fd_blocks(&dir)?;
    Ok(())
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

/// Exercises `field_abi` safe slice wrappers, `EcSizeTruncation`/`EcSizeOverflow` store/div-rem paths,
/// `map_size_error_to_exception_code`, and `finalize_bound_disposition`.
///
/// # Errors
///
/// Returns an error if `DigitCount` construction fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_field_abi_decimal_and_size_errors() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::SizeErrorStatus;
    use coblang_hir::{BlankZeroSpec, NumericSignSpec};
    use coblang_rt::field_abi::{
        dec_div_rem_slice, dec_push_ascii_slice, dec_store_slice, finalize_bound_disposition,
        map_size_error_to_exception_code,
    };
    use coblang_rt::m13_abi::coblang_rt_m13_set_turn;
    use coblang_rt_core::exceptions::ExceptionCode;
    use coblang_rt_core::field_ops::BoundCheckDisposition;

    assert_eq!(
        map_size_error_to_exception_code(SizeErrorStatus::Exact),
        None
    );
    assert_eq!(
        map_size_error_to_exception_code(SizeErrorStatus::Overflowed),
        Some(ExceptionCode::EcSizeOverflow)
    );
    assert_eq!(
        map_size_error_to_exception_code(SizeErrorStatus::DivisionByZero),
        Some(ExceptionCode::EcSizeZeroDivide)
    );
    assert_eq!(
        map_size_error_to_exception_code(SizeErrorStatus::InvalidExponent),
        Some(ExceptionCode::EcSizeExponentiation)
    );
    assert_eq!(
        finalize_bound_disposition(BoundCheckDisposition::RecordedNonFatal(
            "EC-UNKNOWN-CUSTOM-BOUND"
        )),
        0
    );

    let zd2_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(2)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut dst2 = [b'0'; 2];
    let mut rem2 = [b'0'; 2];

    // `RoundingMode::Prohibited` (`4`) with `EcAll` disabled (`EcSizeTruncation` false) vs enabled (`EcSizeTruncation` true):
    let proh =
        coblang_rt_core::field_ops::rounding_to_abi_code(coblang_decimal::RoundingMode::Prohibited);
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
    coblang_rt::coblang_rt_dec_begin();
    assert_eq!(dec_push_ascii_slice(b"12.3"), 0);
    assert_eq!(dec_store_slice(&mut dst2, &zd2_spec, (proh, 0, 0)), 1);

    assert_eq!(
        coblang_rt_m13_set_turn(i32::from(ExceptionCode::EcSizeTruncation.to_abi_id()), 1),
        0
    );
    coblang_rt::coblang_rt_dec_begin();
    assert_eq!(dec_push_ascii_slice(b"12.3"), 0);
    assert_eq!(dec_store_slice(&mut dst2, &zd2_spec, (proh, 0, 0)), 1);

    // `dec_div_rem_slice` with `flag_overflow == 0` when `EcSizeOverflow` is disabled vs enabled:
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
    coblang_rt::coblang_rt_dec_begin();
    assert_eq!(dec_push_ascii_slice(b"25"), 0);
    assert_eq!(dec_push_ascii_slice(b"7"), 0);
    assert_eq!(
        dec_div_rem_slice((&mut dst2, &zd2_spec, 0), (&mut rem2, &zd2_spec), 0),
        0
    );

    assert_eq!(
        coblang_rt_m13_set_turn(i32::from(ExceptionCode::EcSizeOverflow.to_abi_id()), 1),
        0
    );
    coblang_rt::coblang_rt_dec_begin();
    assert_eq!(dec_push_ascii_slice(b"25"), 0);
    assert_eq!(dec_push_ascii_slice(b"7"), 0);
    assert_eq!(
        dec_div_rem_slice((&mut dst2, &zd2_spec, 0), (&mut rem2, &zd2_spec), 0),
        0
    );
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
    Ok(())
}

/// Exercises `check_odo_slice`, `check_sub_slice`, and `check_refmod_slice` across dynamic `>>TURN` modes.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_field_abi_dynamic_bounds() {
    use coblang_rt::field_abi::{check_odo_slice, check_refmod_slice, check_sub_slice};
    use coblang_rt::m13_abi::coblang_rt_m13_set_turn;

    let loc = b"t.cob:10\tITEM";
    // `EcAll` disabled (`!dyn_en` early return on `is_fatal < 0`, plus `has_len == 2` on `is_fatal == 0`):
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
    assert_eq!(check_odo_slice(0, (1, 5), -1, loc), 0);
    assert_eq!(check_sub_slice(0, 5, -1, loc), 0);
    assert_eq!(check_refmod_slice(4, (0, 0, 0), -1, loc), 0);
    assert_eq!(check_refmod_slice(4, (1, 2, 0), 0, loc), 0);

    // `EcAll` enabled (`is_fatal == -1` non-fatal return `2` vs `0`, and `is_fatal == -2` fallthrough):
    assert_eq!(coblang_rt_m13_set_turn(0, 1), 0);
    assert_eq!(check_odo_slice(3, (1, 5), -1, loc), 0);
    assert_eq!(check_odo_slice(0, (1, 5), -1, loc), 2);
    assert_eq!(check_odo_slice(6, (1, 5), -1, loc), 2);
    assert_eq!(check_odo_slice(3, (1, 5), -2, loc), 0);

    assert_eq!(check_sub_slice(2, 5, -1, loc), 0);
    assert_eq!(check_sub_slice(0, 5, -1, loc), 2);
    assert_eq!(check_sub_slice(6, 5, -1, loc), 2);
    assert_eq!(check_sub_slice(2, 5, -2, loc), 0);

    assert_eq!(check_refmod_slice(4, (1, 0, 0), -1, loc), 0);
    assert_eq!(check_refmod_slice(4, (0, 0, 0), -1, loc), 2);
    assert_eq!(check_refmod_slice(4, (5, 0, 0), -1, loc), 2);
    assert_eq!(check_refmod_slice(4, (1, 1, 0), -1, loc), 2);
    assert_eq!(check_refmod_slice(4, (1, 2, 0), -1, loc), 0);
    assert_eq!(check_refmod_slice(4, (1, 2, -1), -1, loc), 2);
    assert_eq!(check_refmod_slice(4, (3, 1, 3), -1, loc), 2);
    assert_eq!(check_refmod_slice(4, (2, 1, 2), -1, loc), 0);
    assert_eq!(check_refmod_slice(4, (1, 1, 2), -2, loc), 0);
    assert_eq!(coblang_rt_m13_set_turn(0, 0), 0);
}

/// Temporarily redirects `STDIN_FILENO` (`0`) to a pipe containing `payload` across `f`.
///
/// # Arguments
///
/// * `payload` - Bytes written to the pipe before closing its write end.
/// * `f` - Closure executed while `fd 0` reads from the pipe.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
#[cfg_attr(
    unix,
    expect(
        unsafe_code,
        reason = "Uses POSIX `pipe`/`dup`/`dup2`/`write`/`close` under `S11_LOCK` so `accept_field_slice(0, ...)` never blocks on open `stdin`."
    )
)]
fn with_piped_stdin<R>(payload: &[u8], f: impl FnOnce() -> R) -> R {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            /// Creates an anonymous POSIX pipe `[read_fd, write_fd]`.
            ///
            /// # Arguments
            ///
            /// * `fds` - Test `*mut i32` fds argument.
            fn pipe(fds: *mut i32) -> i32;
            /// Duplicates file descriptor `oldfd`.
            ///
            /// # Arguments
            ///
            /// * `oldfd` - Test `i32` oldfd argument.
            fn dup(oldfd: i32) -> i32;
            /// Duplicates `oldfd` onto `newfd`.
            ///
            /// # Arguments
            ///
            /// * `oldfd` - Test `i32` oldfd argument.
            /// * `newfd` - Test `i32` newfd argument.
            fn dup2(oldfd: i32, newfd: i32) -> i32;
            /// Writes `count` bytes from `buf` to `fd`.
            ///
            /// # Arguments
            ///
            /// * `fd` - Test `i32` fd argument.
            /// * `buf` - Test `*const c_void` buf argument.
            /// * `count` - Test `usize` count argument.
            fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
            /// Closes file descriptor `fd`.
            ///
            /// # Arguments
            ///
            /// * `fd` - Test `i32` fd argument.
            fn close(fd: i32) -> i32;
        }
        let mut fds = [0_i32; 2];
        // SAFETY: `fds` is a valid 2-element `i32` array; `S11_LOCK` serializes all tests in this binary.
        unsafe {
            assert_eq!(pipe(fds.as_mut_ptr()), 0);
            let [rfd, wfd] = fds;
            let _ignored = write(wfd, payload.as_ptr().cast::<c_void>(), payload.len());
            let _ignored = close(wfd);
            let saved_in = dup(0);
            let _ignored = dup2(rfd, 0);
            let _ignored = close(rfd);
            let out = f();
            if saved_in >= 0 {
                let _ignored = dup2(saved_in, 0);
                let _ignored = close(saved_in);
            }
            out
        }
    }
    #[cfg(windows)]
    {
        let mut out_slot: Option<R> = None;
        test_support::with_stdin_bytes(payload, || {
            out_slot = Some(f());
        });
        out_slot.unwrap_or_else(|| std::process::abort())
    }
}

/// Exercises `m10_abi` `accept_field_slice` and `execute_console_field_accept` 80-column continuation arms.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_m10_console_80col_continuation() {
    use coblang_rt::m10_abi::{accept_field_slice, execute_console_field_accept};

    let make_alpha = |byte_len: u32| {
        encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                byte_len,
                justified: JustifiedSpec::Left,
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        })
    };
    let alpha4 = make_alpha(4);
    let alpha100 = make_alpha(100);

    let mut dst4 = [b' '; 4];
    let rc0 = with_piped_stdin(b"OK\n", || accept_field_slice(0, &mut dst4, &alpha4));
    assert_eq!(rc0, 0);
    assert_eq!(&dst4, b"OK  ");
    assert_eq!(accept_field_slice(1, &mut dst4, &alpha4), 0);

    let run_acc = |dst: &mut [u8], spec: &[u8], inp: &mut dyn std::io::BufRead| -> i32 {
        let mut err_sink = Vec::new();
        let mut no_env = |_: &str| -> Option<String> { None };
        execute_console_field_accept(dst, spec, inp, &mut err_sink, &mut no_env)
    };
    assert_eq!(
        run_acc(&mut dst4, b"", &mut std::io::Cursor::new(b"X\n")),
        -1
    );
    let mut fail1 = ChunkThenFailBufRead::new(&[]);
    assert_eq!(run_acc(&mut dst4, &alpha4, &mut fail1), -1);
    let _ignored = run_acc(&mut dst4, &alpha4, &mut std::io::Cursor::new(b""));
    assert_eq!(
        run_acc(&mut dst4, &alpha4, &mut std::io::Cursor::new(b"HI\r\n")),
        0
    );
    assert_eq!(&dst4, b"HI  ");

    let mut dst100 = [b' '; 100];
    let mut full_in = [b'A'; 80].to_vec();
    full_in.push(b'\n');
    full_in.extend_from_slice(&[b'B'; 25]);
    full_in.push(b'\n');
    assert_eq!(
        run_acc(&mut dst100, &alpha100, &mut std::io::Cursor::new(full_in)),
        0
    );

    let mut short_cont = [b'C'; 80].to_vec();
    short_cont.extend_from_slice(b"\nTAIL\nEXTRA\n");
    assert_eq!(
        run_acc(
            &mut dst100,
            &alpha100,
            &mut std::io::Cursor::new(short_cont)
        ),
        0
    );

    let mut eof_cont = [b'D'; 80].to_vec();
    eof_cont.push(b'\n');
    assert_eq!(
        run_acc(&mut dst100, &alpha100, &mut std::io::Cursor::new(&eof_cont)),
        0
    );
    let mut fail2 = ChunkThenFailBufRead::new(&[&eof_cont]);
    assert_eq!(run_acc(&mut dst100, &alpha100, &mut fail2), 0);
}

/// Exercises `m10_abi` unsigned zoned decimal console `ACCEPT` arms and safe slice/null-probe wrappers.
///
/// # Errors
///
/// Returns an error if `DigitCount` construction fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn exercise_m10_console_zoned_and_wrappers() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::OverpunchDialect;
    use coblang_hir::{BlankZeroSpec, NumericSignSpec};
    use coblang_rt::m10_abi::{
        execute_console_field_accept, insp_set_direction_abi, str_set_dst_spec_checked,
        utf8_refmod_len_checked, utf8_refmod_off_checked,
    };

    let alpha4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zd4_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let zd4_ascii = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(zd4_ty.clone()),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut ebcdic_desc = MoveFieldDesc::standard_gnu(zd4_ty);
    ebcdic_desc.overpunch = OverpunchDialect::EbcdicIbm;
    let zd4_ebcdic = encode_field_spec(&RuntimeFieldSpec {
        desc: ebcdic_desc,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut dst4 = [b' '; 4];
    let mut err_sink = Vec::new();
    let mut no_env = |_: &str| -> Option<String> { None };
    assert_eq!(
        execute_console_field_accept(
            &mut dst4,
            &zd4_ascii,
            &mut std::io::Cursor::new(b"1234\n"),
            &mut err_sink,
            &mut no_env
        ),
        0
    );
    assert_eq!(&dst4, b"1234");
    assert_eq!(
        execute_console_field_accept(
            &mut dst4,
            &zd4_ebcdic,
            &mut std::io::Cursor::new(b"1234\n"),
            &mut err_sink,
            &mut no_env
        ),
        0
    );
    assert_eq!(dst4, [0xF1, 0xF2, 0xF3, 0xF4]);
    let _ignored = execute_console_field_accept(
        &mut dst4,
        &zd4_ascii,
        &mut std::io::Cursor::new(b"12\n"),
        &mut err_sink,
        &mut no_env,
    );
    let _ignored = execute_console_field_accept(
        &mut dst4,
        &zd4_ascii,
        &mut std::io::Cursor::new(b"12AB\n"),
        &mut err_sink,
        &mut no_env,
    );
    let _ignored = execute_console_field_accept(
        &mut [],
        &zd4_ascii,
        &mut std::io::Cursor::new(b"12\n"),
        &mut err_sink,
        &mut no_env,
    );

    assert_eq!(insp_set_direction_abi(0), 0);
    assert_eq!(insp_set_direction_abi(1), 0);
    coblang_rt::coblang_rt_str_begin();
    assert_eq!(str_set_dst_spec_checked(None), -1);
    assert_eq!(str_set_dst_spec_checked(Some(b"bad")), -1);
    assert_eq!(str_set_dst_spec_checked(Some(&alpha4)), 0);
    assert_eq!(utf8_refmod_off_checked(None, 1), 0);
    assert_eq!(utf8_refmod_off_checked(Some("héllo".as_bytes()), 2), 1);
    assert_eq!(utf8_refmod_len_checked(None, 0, 1), 0);
    assert_eq!(utf8_refmod_len_checked(Some("héllo".as_bytes()), 1, 2), 3);
    Ok(())
}

/// Covers remaining `field_abi` and `m10_abi` safe slice wrappers, dynamic bound modes, and 80-col `ACCEPT`.
///
/// # Errors
///
/// Returns an error if field descriptor setup fails.
#[test]
fn field_and_m10_abi_slice_and_console_accept_closure() -> Result<()> {
    let _g = acquire_clean_guard();
    exercise_field_abi_decimal_and_size_errors()?;
    exercise_field_abi_dynamic_bounds();
    exercise_m10_console_80col_continuation();
    exercise_m10_console_zoned_and_wrappers()
}

/// Covers `coblang_rt_edit_i128_fast` positive/negative `i128` formatting and null/malformed pointer guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Tests exported C-ABI `coblang_rt_edit_i128_fast` with valid and null pointers."
)]
fn phase5_edit_i128_fast_abi_surface_and_guards() -> Result<()> {
    use coblang_common::{CoblangError, DigitCount, ScaleFactor};
    use coblang_hir::{BlankZeroSpec, PicEditOp, Signedness};
    use coblang_pic::{FastNumericEditTemplate, NumericEditConfig};
    use coblang_rt::coblang_rt_edit_i128_fast;

    let ops = [
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::DigitSlot,
        PicEditOp::InsertDecimalPoint,
        PicEditOp::DigitSlot,
        PicEditOp::DigitSlot,
        PicEditOp::FixedCreditCr,
    ];
    let cfg = NumericEditConfig::standard(
        DigitCount::try_new(4)?,
        ScaleFactor::try_new(2)?,
        Signedness::Signed,
        BlankZeroSpec::RetainZero,
    );
    let wire = FastNumericEditTemplate::try_compile(&ops, cfg)
        .ok_or_else(|| CoblangError::PictureCodec {
            picture: String::from("tpl"),
            message: String::from("tpl"),
        })?
        .encode_wire();
    let mut dst = [0_u8; 8];
    let neg_v: i128 = -1234;
    let lo = u64::try_from(neg_v.cast_unsigned() & u128::from(u64::MAX)).unwrap_or(0);
    let hi = i64::from_ne_bytes(
        u64::try_from(neg_v.cast_unsigned() >> 64)
            .unwrap_or(0)
            .to_ne_bytes(),
    );
    // SAFETY: `dst` and `wire` are valid non-overlapping buffers, and null pointers test the explicit guard branches.
    unsafe {
        assert_eq!(
            coblang_rt_edit_i128_fast(
                lo,
                hi,
                0,
                dst.as_mut_ptr(),
                dst.len(),
                wire.as_ptr(),
                wire.len()
            ),
            0
        );
        assert_eq!(&dst, b"$12.34CR");
        assert_eq!(
            coblang_rt_edit_i128_fast(0, 0, 0, dst.as_mut_ptr(), dst.len(), ptr::null(), 4),
            -1
        );
        assert_eq!(
            coblang_rt_edit_i128_fast(0, 0, 0, ptr::null_mut(), 8, wire.as_ptr(), wire.len()),
            -1
        );
        let bad = [99_u8; 4];
        assert_eq!(
            coblang_rt_edit_i128_fast(
                0,
                0,
                0,
                dst.as_mut_ptr(),
                dst.len(),
                bad.as_ptr(),
                bad.len()
            ),
            -1
        );
    }
    Ok(())
}

/// Covers Phase 6 `coblang_rt_unstring_byte_fast` and `unstring_byte_fast_checked` outcomes and null guards.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(
    unsafe_code,
    reason = "Exercises valid and null-pointer arguments on `coblang_rt_unstring_byte_fast`."
)]
fn phase6_unstring_byte_fast_abi_surface_and_guards() {
    use coblang_rt::coblang_rt_unstring_byte_fast;
    use coblang_rt::m10_abi::unstring_byte_fast_checked;

    let mut d1 = [b'?'; 8];
    let mut d2 = [b'?'; 8];
    let mut d3 = [b'?'; 8];
    let flags_single = u32::from(b'|') | (0x20_u32 << 8);
    let flags_all = flags_single | 0x1_0000;

    {
        let mut slots: [&mut [u8]; 3] = [&mut d1, &mut d2, &mut d3];
        assert_eq!(
            unstring_byte_fast_checked(Some(b"ONE|TWO|THREE"), flags_single, &mut slots),
            0
        );
        assert_eq!(
            unstring_byte_fast_checked(None, flags_single, &mut slots),
            -1
        );
    }
    assert_eq!(&d1, b"ONE     ");
    assert_eq!(&d2, b"TWO     ");
    assert_eq!(&d3, b"THREE   ");

    {
        let mut slots: [&mut [u8]; 2] = [&mut d1, &mut d2];
        assert_eq!(
            unstring_byte_fast_checked(Some(b"A|||B|EXTRA"), flags_all, &mut slots),
            1
        );
    }
    assert_eq!(&d1, b"A       ");
    assert_eq!(&d2, b"B       ");

    // Direct C-ABI null/zero-count/null-slot guards.
    let src = b"X|Y";
    let mut zero_slot = [0_u8; 0];
    let bad_ptrs: [*mut u8; 2] = [zero_slot.as_mut_ptr(), ptr::null_mut()];
    let lens_zero_ok: [u64; 2] = [0, 0];
    let lens_null_bad: [u64; 2] = [0, 4];
    // SAFETY: Validated pointer/length combinations testing `dst_count == 0`, null `dst_ptrs`/`dst_lens`, zero-len slot, and null non-zero slot.
    unsafe {
        assert_eq!(
            coblang_rt_unstring_byte_fast(
                src.as_ptr(),
                src.len(),
                flags_single,
                ptr::null(),
                ptr::null(),
                0
            ),
            1
        );
        assert_eq!(
            coblang_rt_unstring_byte_fast(
                src.as_ptr(),
                src.len(),
                flags_single,
                ptr::null(),
                lens_zero_ok.as_ptr(),
                2
            ),
            -1
        );
        assert_eq!(
            coblang_rt_unstring_byte_fast(
                src.as_ptr(),
                src.len(),
                flags_single,
                bad_ptrs.as_ptr(),
                ptr::null(),
                2
            ),
            -1
        );
        assert_eq!(
            coblang_rt_unstring_byte_fast(
                src.as_ptr(),
                src.len(),
                flags_single,
                bad_ptrs.as_ptr(),
                lens_zero_ok.as_ptr(),
                2
            ),
            0
        );
        assert_eq!(
            coblang_rt_unstring_byte_fast(
                src.as_ptr(),
                src.len(),
                flags_single,
                bad_ptrs.as_ptr(),
                lens_null_bad.as_ptr(),
                2
            ),
            -1
        );
    }
}

/// Covers `DISPLAY ... UPON PRINTER` (`stdout`, `COB_DISPLAY_PRINT_FILE`, and `COB_DISPLAY_PRINT_PIPE`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn display_upon_printer_abi_coverage() -> Result<()> {
    let _g = acquire_clean_guard();
    let tmp = make_scratch_dir("upon-prt")?;

    coblang_rt::field_abi::reset_display_upon_streams();
    set_env_overrides(&[]);
    coblang_rt::field_abi::coblang_rt_disp_begin();
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(b"PRN-STDOUT"));
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    assert_eq!(
        coblang_rt::field_abi::flush_staged_display_to(2, 1, &mut out_buf, &mut err_buf),
        0
    );
    assert_eq!(out_buf, b"PRN-STDOUT\n");

    let prt_file = tmp.join("prt.log");
    set_env_overrides(&[("COB_DISPLAY_PRINT_FILE", &prt_file.to_string_lossy())]);
    coblang_rt::field_abi::coblang_rt_disp_begin();
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(b"PRN-FILE"));
    assert_eq!(
        coblang_rt::field_abi::flush_staged_display_to(2, 1, &mut out_buf, &mut err_buf),
        0
    );
    assert_eq!(fs::read(&prt_file)?, b"PRN-FILE\n");

    let pipe_out1 = tmp.join("pipe1.log");
    let pipe_out2 = tmp.join("pipe2.log");
    let cmd1 = format!("cat > \"{}\"", pipe_out1.display());
    let cmd2 = format!("cat > \"{}\"", pipe_out2.display());
    for (cmd, msg) in [
        (&cmd1, &b"P1A"[..]),
        (&cmd1, &b"P1B"[..]),
        (&cmd2, &b"P2A"[..]),
    ] {
        set_env_overrides(&[("COB_DISPLAY_PRINT_PIPE", cmd)]);
        coblang_rt::field_abi::coblang_rt_disp_begin();
        with_global_runtime(|rt| rt.display_staging_mut().push_raw(msg));
        assert_eq!(
            coblang_rt::field_abi::flush_staged_display_to(2, 1, &mut out_buf, &mut err_buf),
            0
        );
    }
    coblang_rt::field_abi::reset_display_upon_streams();
    assert_eq!(fs::read(&pipe_out1)?, b"P1A\nP1B\n");
    assert_eq!(fs::read(&pipe_out2)?, b"P2A\n");
    set_env_overrides(&[]);
    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}

/// Covers `DISPLAY ... UPON SYSPUNCH` (`COB_DISPLAY_PUNCH_FILE` unset/invalid/truncate/append) and `validate_and_write_display` device routing.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[expect(
    unsafe_code,
    reason = "Exercises `validate_and_write_display` with valid stack descriptor slices."
)]
#[test]
fn display_upon_syspunch_and_validate_write_display_abi_coverage() -> Result<()> {
    let _g = acquire_clean_guard();
    let tmp = make_scratch_dir("upon-punch")?;
    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    coblang_rt::field_abi::reset_display_upon_streams();

    set_env_overrides(&[]);
    coblang_rt::field_abi::coblang_rt_disp_begin();
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(b"SKIP1"));
    assert_eq!(
        coblang_rt::field_abi::flush_staged_display_to(3, 1, &mut out_buf, &mut err_buf),
        -1
    );
    let first_err_len = err_buf.len();
    assert!(first_err_len > 0);
    coblang_rt::field_abi::coblang_rt_disp_begin();
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(b"SKIP2"));
    assert_eq!(
        coblang_rt::field_abi::flush_staged_display_to(3, 1, &mut out_buf, &mut err_buf),
        -1
    );
    assert_eq!(err_buf.len(), first_err_len);

    coblang_rt::field_abi::reset_display_upon_streams();
    let loc_bytes = b"PROG;;42\tpunch.cob";
    let verb_bytes = b"DISPLAY";
    // SAFETY: `loc_bytes` and `verb_bytes` point to valid readable static byte slices.
    unsafe {
        let _ignored = coblang_rt_m13_set_stmt_loc(
            loc_bytes.as_ptr(),
            loc_bytes.len(),
            verb_bytes.as_ptr(),
            verb_bytes.len(),
        );
    }
    set_env_overrides(&[("COB_DISPLAY_PUNCH_FILE", &tmp.to_string_lossy())]);
    coblang_rt::field_abi::coblang_rt_disp_begin();
    with_global_runtime(|rt| rt.display_staging_mut().push_raw(b"BAD-DIR"));
    assert_eq!(
        coblang_rt::field_abi::flush_staged_display_to(3, 1, &mut out_buf, &mut err_buf),
        -1
    );
    assert!(String::from_utf8_lossy(&err_buf).contains("punch.cob:42: warning:"));
    // SAFETY: zero-length slices clear armed statement location without reading pointers.
    unsafe {
        let _ignored = coblang_rt_m13_set_stmt_loc(ptr::null(), 0, ptr::null(), 0);
    }

    let punch_file = tmp.join("punch.out");
    fs::write(&punch_file, b"OLD-STALE")?;
    for msg in [&b"LINE1"[..], &b"LINE2"[..]] {
        set_env_overrides(&[("COB_DISPLAY_PUNCH_FILE", &punch_file.to_string_lossy())]);
        coblang_rt::field_abi::coblang_rt_disp_begin();
        with_global_runtime(|rt| rt.display_staging_mut().push_raw(msg));
        assert_eq!(
            coblang_rt::field_abi::flush_staged_display_to(3, 1, &mut out_buf, &mut err_buf),
            0
        );
    }
    assert_eq!(fs::read(&punch_file)?, b"LINE1\nLINE2\n");

    let item = b"V";
    let ptrs = [item.as_ptr()];
    let lens = [1_usize];
    let kinds = [0_u8];
    let scales = [0_i16];
    for dev in [2, 3] {
        // SAFETY: `ptrs`, `lens`, `kinds`, and `scales` each span 1 valid element.
        unsafe {
            coblang_rt::validate_and_write_display(
                dev,
                1,
                (
                    ptrs.as_ptr(),
                    lens.as_ptr(),
                    kinds.as_ptr(),
                    scales.as_ptr(),
                    1,
                ),
                &mut out_buf,
                &mut err_buf,
            )?;
        }
    }
    set_env_overrides(&[]);
    coblang_rt::field_abi::reset_display_upon_streams();
    let _ignored = fs::remove_dir_all(&tmp);
    Ok(())
}
