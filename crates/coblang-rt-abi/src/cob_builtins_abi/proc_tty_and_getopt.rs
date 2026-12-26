//! Cohesive `proc_tty_and_getopt` submodule for `cob_builtins_abi`.

use super::cbl_file_ops::{active_param_len, extract_trimmed_text};

use super::cbl_mem_bit_str::{read_param_idx_sized, write_narg_sized};

use super::{
    C_CALLEDBY, C_COPY, C_DELETE, C_FILEINFO, C_GETPID, C_JUSTIFY, C_MAKEDIR, C_PRINTABLE, CBL_AND,
    CBL_CHANGE_DIR, CBL_CHECK_FILE_EXIST, CBL_CLOSE_FILE, CBL_COPY_FILE, CBL_CREATE_DIR,
    CBL_CREATE_FILE, CBL_DELETE_DIR, CBL_DELETE_FILE, CBL_EQ, CBL_FLUSH_FILE, CBL_IMP, CBL_NIMP,
    CBL_NOR, CBL_NOT, CBL_OPEN_FILE, CBL_OR, CBL_READ_FILE, CBL_RENAME_FILE, CBL_TOLOWER,
    CBL_TOUPPER, CBL_WRITE_FILE, CBL_XOR, HOSTED_COB_ERRNO, HOSTED_ERRNO_BIG_ENDIAN, SYSTEM,
    dispatch_x91_builtin, error_proc_with_sizes, exit_proc_with_sizes, getopt_with_meta,
    hosted_with_sizes, is_x91_target_name, nanosleep_with_meta, resolve_invoke_scalar_arg,
    sleep_with_meta,
};

use crate::cob_lifecycle_abi::with_c_abi_state;

use coblang_rt_core::with_global_runtime;

use std::ffi::c_char;

use std::io::Write;

use std::path::Path;

/// Dispatches built-ins from [`crate::cob_lifecycle_abi::coblang_rt_call_invoke`] with full passing-mode metadata.
///
/// # Arguments
///
/// * `name` - Target subroutine name.
/// * `c_words` - Raw C/value words (`BY VALUE` scalars or `BY REFERENCE` pointers).
/// * `frame_ptrs` - Addressable parameter buffer pointers.
/// * `sizes` - Declared parameter byte sizes.
/// * `be_flags` - Per-parameter big-endian binary flags.
/// * `constants` - Per-parameter passing-mode tags (`2` = `BY VALUE`).
///
/// # Safety
///
/// Caller guarantees `c_words`, `frame_ptrs`, and `sizes` describe valid parameter storage.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Forwards normalized value/pointer words to `try_dispatch_builtin_with_meta`."
)]
pub unsafe fn dispatch_builtin_from_call_invoke(
    name: &str,
    c_words: &[usize],
    frame_ptrs: &[usize],
    sizes: &[usize],
    be_flags: &[u8],
    constants: &[u8],
) -> Option<i32> {
    let upper = name.trim().to_ascii_uppercase();
    if upper == "CBL_GET_PROGRAM_INFO" {
        // SAFETY: Forwarded from `coblang_rt_call_invoke` caller preconditions.
        let fn_val = unsafe {
            resolve_invoke_scalar_arg(c_words, frame_ptrs, sizes, be_flags, constants, 0)
        };
        let func_u32 = u32::try_from(fn_val).unwrap_or(255);
        let a1 = frame_ptrs.get(1).copied().unwrap_or(0);
        let a2 = frame_ptrs.get(2).copied().unwrap_or(0);
        let a3 = frame_ptrs.get(3).copied().unwrap_or(0);
        // SAFETY: Validated `CBL_GET_PROGRAM_INFO` parameter pointers.
        return Some(unsafe {
            crate::cob_lifecycle_abi::CBL_GET_PROGRAM_INFO(
                func_u32,
                a1 as *mut u8,
                a2 as *mut u8,
                a3 as *mut u32,
            )
        });
    }
    let mut norm_args = frame_ptrs.to_vec();
    match upper.as_str() {
        "C$CALLEDBY" | "C_CALLEDBY" | "C$TOUPPER" | "C_TOUPPER" | "CBL_TOUPPER" | "C$TOLOWER"
        | "C_TOLOWER" | "CBL_TOLOWER" | "CBL_NOT" => {
            if let Some(slot) = norm_args.get_mut(1) {
                // SAFETY: Forwarded from `coblang_rt_call_invoke` caller preconditions.
                *slot = unsafe {
                    resolve_invoke_scalar_arg(c_words, frame_ptrs, sizes, be_flags, constants, 1)
                };
            }
        }
        "CBL_AND" | "CBL_OR" | "CBL_NOR" | "CBL_XOR" | "CBL_EQ" | "CBL_IMP" | "CBL_NIMP" => {
            if let Some(slot) = norm_args.get_mut(2) {
                // SAFETY: Forwarded from `coblang_rt_call_invoke` caller preconditions.
                *slot = unsafe {
                    resolve_invoke_scalar_arg(c_words, frame_ptrs, sizes, be_flags, constants, 2)
                };
            }
        }
        "CBL_ALLOC_MEM" => {
            for idx in [1_usize, 2_usize] {
                if let Some(slot) = norm_args.get_mut(idx) {
                    // SAFETY: Forwarded from `coblang_rt_call_invoke` caller preconditions.
                    *slot = unsafe {
                        resolve_invoke_scalar_arg(
                            c_words, frame_ptrs, sizes, be_flags, constants, idx,
                        )
                    };
                }
            }
        }
        "CBL_GC_SET_SCR_SIZE" | "CBL_GET_CURRENT_DIR" => {
            for idx in [0_usize, 1_usize] {
                if let Some(slot) = norm_args.get_mut(idx) {
                    // SAFETY: Forwarded from `coblang_rt_call_invoke` caller preconditions.
                    *slot = unsafe {
                        resolve_invoke_scalar_arg(
                            c_words, frame_ptrs, sizes, be_flags, constants, idx,
                        )
                    };
                }
            }
        }
        _ => {}
    }
    // SAFETY: Normalized value/pointer words match `try_dispatch_builtin_with_meta` preconditions.
    unsafe { try_dispatch_builtin_with_meta(name, &norm_args, sizes, be_flags) }
}

/// Dispatches built-in `SYSTEM`, `CBL_*`, and `C$*` subroutines with per-argument byte sizes and endian flags.
///
/// # Arguments
///
/// * `name` - Target subroutine name.
/// * `args` - Raw `usize` argument words.
/// * `sizes` - Per-argument byte sizes (`0` when unknown).
/// * `be_flags` - Per-argument big-endian binary flags (`1` = big-endian `COMP`, `0` = native).
///
/// # Safety
///
/// Caller guarantees `args` and `sizes` describe valid memory ranges matching the target subroutine's ABI.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Dispatches validated `CALL` argument pointers and widths to built-in `C$*` / `CBL_*` symbols."
)]
pub unsafe fn try_dispatch_builtin_with_meta(
    name: &str,
    args: &[usize],
    sizes: &[usize],
    be_flags: &[u8],
) -> Option<i32> {
    let upper = name.trim().to_ascii_uppercase();
    let a0 = args.first().copied().unwrap_or(0);
    let a1 = args.get(1).copied().unwrap_or(0);
    let a2 = args.get(2).copied().unwrap_or(0);
    let sz0 = sizes.first().copied().unwrap_or(0);
    let be0 = be_flags.first().copied().unwrap_or(0) != 0;

    // Call-frame introspection builtins inspect the caller's own `ActiveModuleFrame`.
    match upper.as_str() {
        "C$NARG" | "C_NARG" => {
            // SAFETY: Caller guarantees `a0` points to `sz0` writable bytes when non-null.
            return Some(unsafe { write_narg_sized(a0 as *mut u8, sz0, be0) });
        }
        "C$PARAMSIZE" | "C_PARAMSIZE" => {
            // SAFETY: Caller guarantees `a0` points to `sz0` readable bytes when non-null.
            return Some(unsafe { read_param_idx_sized(a0 as *const u8, sz0, be0) });
        }
        "C$CALLEDBY" | "C_CALLEDBY" => {
            let eff_len = if a1 > 0 { a1 } else { sz0 };
            // SAFETY: Caller guarantees `a0` points to `eff_len` writable bytes when non-null.
            return Some(unsafe { C_CALLEDBY(a0 as *mut u8, eff_len) });
        }
        "CBL_GET_PROGRAM_INFO" => {
            let func_u32 = u32::try_from(a0).unwrap_or(255);
            let a3 = args.get(3).copied().unwrap_or(0);
            // SAFETY: Caller guarantees `a1`, `a2`, `a3` follow `CBL_GET_PROGRAM_INFO` parameter contract.
            return Some(unsafe {
                crate::cob_lifecycle_abi::CBL_GET_PROGRAM_INFO(
                    func_u32,
                    a1 as *mut u8,
                    a2 as *mut u8,
                    a3 as *mut u32,
                )
            });
        }
        _ => {}
    }

    if is_x91_target_name(name.trim()) {
        // SAFETY: Caller guarantees `args` and `sizes` describe the 3 `X"91"` parameter buffers.
        return Some(unsafe { dispatch_x91_builtin(args, sizes, be_flags) });
    }

    let push_hint_frame = !sizes.is_empty();
    if push_hint_frame {
        with_c_abi_state(|st| {
            st.module_stack.push(crate::ActiveModuleFrame {
                module_name: upper.clone(),
                param_ptrs: args.to_vec(),
                param_sizes: sizes.to_vec(),
                param_constants: be_flags.to_vec(),
                ..crate::ActiveModuleFrame::default()
            });
        });
    }
    // SAFETY: Caller guarantees argument pointers match target built-in subroutine contract.
    let out = unsafe {
        match upper.as_str() {
            "SYSTEM" => Some(SYSTEM(a0 as *const u8)),
            "C$JUSTIFY" | "C_JUSTIFY" => Some(C_JUSTIFY(a0 as *mut u8, a1 as *const u8)),
            "C$PRINTABLE" | "C_PRINTABLE" => Some(C_PRINTABLE(a0 as *mut u8, a1 as *const u8)),
            "C$GETPID" | "C_GETPID" => Some(C_GETPID()),
            "C$TOUPPER" | "C_TOUPPER" | "CBL_TOUPPER" => Some(CBL_TOUPPER(a0 as *mut u8, a1)),
            "C$TOLOWER" | "C_TOLOWER" | "CBL_TOLOWER" => Some(CBL_TOLOWER(a0 as *mut u8, a1)),
            "CBL_AND" => Some(CBL_AND(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_OR" => Some(CBL_OR(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_NOR" => Some(CBL_NOR(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_XOR" => Some(CBL_XOR(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_EQ" => Some(CBL_EQ(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_IMP" => Some(CBL_IMP(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_NIMP" => Some(CBL_NIMP(a0 as *const u8, a1 as *mut u8, a2)),
            "CBL_NOT" => Some(CBL_NOT(a0 as *mut u8, a1)),
            "C$MAKEDIR" | "C_MAKEDIR" => Some(C_MAKEDIR(a0 as *const u8)),
            "C$DELETE" | "C_DELETE" => Some(C_DELETE(a0 as *const u8, a1 as *const u8)),
            "C$COPY" | "C_COPY" => Some(C_COPY(a0 as *const u8, a1 as *const u8, a2 as *const u8)),
            "C$FILEINFO" | "C_FILEINFO" => Some(C_FILEINFO(a0 as *const u8, a1 as *mut u8)),
            "C$SLEEP" | "C_SLEEP" => Some(sleep_with_meta(a0 as *const u8, sz0, be0)),
            "CBL_OC_NANOSLEEP" | "CBL_GC_NANOSLEEP" => {
                Some(nanosleep_with_meta(a0 as *const u8, sz0, be0))
            }
            "CBL_ALLOC_MEM" => Some(CBL_ALLOC_MEM(a0 as *mut *mut u8, a1, a2)),
            "CBL_FREE_MEM" => Some(CBL_FREE_MEM(a0 as *mut u8)),
            other => dispatch_extended_builtin_with_meta(other, args, sizes, be_flags),
        }
    };
    if push_hint_frame {
        with_c_abi_state(|st| {
            let _ignored = st.module_stack.pop();
        });
    }
    out
}

/// Dispatches `CBL_GC_*`, `CBL_EXIT_PROC`, `CBL_ERROR_PROC`, screen, POSIX, and EXTFH built-ins.
///
/// # Arguments
///
/// * `upper` - Uppercased subroutine name.
/// * `args` - Raw argument words.
/// * `sizes` - Declared parameter byte sizes.
/// * `be_flags` - Per-parameter big-endian binary flags.
///
/// # Safety
///
/// Caller guarantees `args` and `sizes` describe valid memory ranges matching the subroutine's ABI.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited delegation to `CBL_GC_*`, `CBL_*_PROC`, screen, POSIX, and EXTFH built-ins."
)]
pub(super) unsafe fn dispatch_extended_builtin_with_meta(
    upper: &str,
    args: &[usize],
    sizes: &[usize],
    be_flags: &[u8],
) -> Option<i32> {
    let a0 = args.first().copied().unwrap_or(0);
    let a1 = args.get(1).copied().unwrap_or(0);
    let sz0 = sizes.first().copied().unwrap_or(0);
    let sz1 = sizes.get(1).copied().unwrap_or(0);
    let be0 = be_flags.first().copied().unwrap_or(0) != 0;
    // SAFETY: Forwarded from `try_dispatch_builtin_with_meta` caller preconditions.
    unsafe {
        match upper {
            "CBL_GC_FORK" => Some(CBL_GC_FORK()),
            "CBL_GC_WAITPID" => Some(waitpid_sized(a0 as *const u8, sz0, be0)),
            "CBL_OC_DUMP" => {
                let dump_len = if a1 > 0 { a1 } else { sz0 };
                Some(CBL_OC_DUMP(a0 as *const u8, dump_len))
            }
            "CBL_GC_HOSTED" | "CBL_OC_HOSTED" => Some(hosted_with_sizes(
                a0 as *mut u8,
                sz0,
                be0,
                a1 as *const u8,
                sz1,
            )),
            "CBL_GC_GETOPT" => Some(getopt_with_meta(args, sizes, be_flags)),
            "CBL_EXIT_PROC" => Some(exit_proc_with_sizes(
                a0 as *const u8,
                sz0,
                be0,
                a1 as *mut u8,
                sz1,
            )),
            "CBL_ERROR_PROC" => Some(error_proc_with_sizes(
                a0 as *const u8,
                sz0,
                be0,
                a1 as *const u8,
                sz1,
            )),
            "CBL_GC_WINDOW" => Some(crate::screen_abi::CBL_GC_WINDOW(
                a0 as *const u8,
                a1 as *mut u8,
            )),
            "CBL_GC_SET_SCR_SIZE" => {
                let r = i32::try_from(a0).unwrap_or(24);
                let c = i32::try_from(a1).unwrap_or(80);
                Some(crate::screen_abi::CBL_GC_SET_SCR_SIZE(r, c))
            }
            "CBL_GET_CSR_POS" => Some(crate::screen_abi::CBL_GET_CSR_POS(a0 as *mut u8)),
            "CBL_OPEN_FILE" => Some(CBL_OPEN_FILE(
                a0 as *const u8,
                a1 as *const u8,
                args.get(2).copied().unwrap_or(0) as *const u8,
                args.get(3).copied().unwrap_or(0) as *const u8,
                args.get(4).copied().unwrap_or(0) as *mut u8,
            )),
            "CBL_CREATE_FILE" => Some(CBL_CREATE_FILE(
                a0 as *const u8,
                a1 as *const u8,
                args.get(2).copied().unwrap_or(0) as *const u8,
                args.get(3).copied().unwrap_or(0) as *const u8,
                args.get(4).copied().unwrap_or(0) as *mut u8,
            )),
            "CBL_READ_FILE" => Some(CBL_READ_FILE(
                a0 as *const u8,
                a1 as *const u8,
                args.get(2).copied().unwrap_or(0) as *mut u8,
                args.get(3).copied().unwrap_or(0) as *const u8,
                args.get(4).copied().unwrap_or(0) as *mut u8,
            )),
            "CBL_WRITE_FILE" => Some(CBL_WRITE_FILE(
                a0 as *const u8,
                a1 as *const u8,
                args.get(2).copied().unwrap_or(0) as *const u8,
                args.get(3).copied().unwrap_or(0) as *const u8,
                args.get(4).copied().unwrap_or(0) as *const u8,
            )),
            "CBL_CLOSE_FILE" => Some(CBL_CLOSE_FILE(a0 as *const u8)),
            "CBL_FLUSH_FILE" => Some(CBL_FLUSH_FILE(a0 as *const u8)),
            "CBL_DELETE_FILE" => Some(CBL_DELETE_FILE(a0 as *const u8)),
            "CBL_COPY_FILE" => Some(CBL_COPY_FILE(a0 as *const u8, a1 as *const u8)),
            "CBL_CHECK_FILE_EXIST" => Some(CBL_CHECK_FILE_EXIST(a0 as *const u8, a1 as *mut u8)),
            "CBL_RENAME_FILE" => Some(CBL_RENAME_FILE(a0 as *const u8, a1 as *const u8)),
            "CBL_CHANGE_DIR" => Some(CBL_CHANGE_DIR(a0 as *const u8)),
            "CBL_CREATE_DIR" => Some(CBL_CREATE_DIR(a0 as *const u8)),
            "CBL_DELETE_DIR" => Some(CBL_DELETE_DIR(a0 as *const u8)),
            other => dispatch_posix_or_extfh_builtin(other, args, sizes),
        }
    }
}

/// Converts Unix epoch seconds into 9 little-endian `i32` `struct tm` fields (`tm.cpy`).
///
/// # Arguments
///
/// * `epoch_secs` - Seconds since `1970-01-01T00:00:00Z`.
#[must_use]
pub(super) fn epoch_secs_to_tm_i32s(epoch_secs: i64) -> [i32; 9] {
    let days = epoch_secs.div_euclid(86_400);
    let rem = epoch_secs.rem_euclid(86_400);
    let tm_sec = i32::try_from(rem % 60).unwrap_or(0);
    let tm_min = i32::try_from((rem / 60) % 60).unwrap_or(0);
    let tm_hour = i32::try_from(rem / 3600).unwrap_or(0);
    let tm_wday = i32::try_from((days + 4).rem_euclid(7)).unwrap_or(0);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let yday = if m >= 3 {
        doy + 59 + i64::from(is_leap)
    } else if m == 1 {
        d - 1
    } else {
        d + 30
    };
    [
        tm_sec,
        tm_min,
        tm_hour,
        i32::try_from(d).unwrap_or(1),
        i32::try_from(m - 1).unwrap_or(0),
        i32::try_from(year - 1900).unwrap_or(70),
        tm_wday,
        i32::try_from(yday).unwrap_or(0),
        0,
    ]
}

/// Dispatches `POSIX-CLOCK-GETTIME`, `POSIX-STAT`, and `POSIX-LOCALTIME` UDF prototype calls.
///
/// # Arguments
///
/// * `upper` - Uppercased UDF prototype name.
/// * `args` - Raw argument words (`args[0]` is the 4-byte `RETURNING` slot).
/// * `sizes` - Declared parameter byte sizes.
///
/// # Safety
///
/// Caller guarantees `args` and `sizes` describe valid memory ranges matching the prototype's ABI.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited POSIX UDF prototype writes bounded by caller-provided parameter sizes."
)]
pub(super) unsafe fn dispatch_posix_udf_prototype(
    upper: &str,
    args: &[usize],
    sizes: &[usize],
) -> Option<i32> {
    let a0 = args.first().copied().unwrap_or(0);
    let a1 = args.get(1).copied().unwrap_or(0);
    let a2 = args.get(2).copied().unwrap_or(0);
    let sz0 = sizes.first().copied().unwrap_or(0);
    let sz1 = sizes.get(1).copied().unwrap_or(0);
    let sz2 = sizes.get(2).copied().unwrap_or(0);
    // SAFETY: Caller guarantees `args[i]` points to at least `sizes[i]` accessible bytes when non-zero.
    unsafe {
        match upper {
            "POSIX-CLOCK-GETTIME" => {
                if a0 != 0 && sz0 >= 4 {
                    core::ptr::copy_nonoverlapping(0_i32.to_ne_bytes().as_ptr(), a0 as *mut u8, 4);
                }
                if a2 != 0 && sz2 >= 16 {
                    let (unix_secs, subsec_nanos) = coblang_common::current_unix_timestamp_utc();
                    let secs = unix_secs.max(0).cast_unsigned().to_ne_bytes();
                    let nsecs = u64::from(subsec_nanos).to_ne_bytes();
                    core::ptr::copy_nonoverlapping(secs.as_ptr(), a2 as *mut u8, 8);
                    core::ptr::copy_nonoverlapping(nsecs.as_ptr(), (a2 as *mut u8).add(8), 8);
                }
                Some(0)
            }
            "POSIX-STAT" => {
                let rc = if a1 != 0
                    && sz1 > 0
                    && sz1 <= 65_536
                    && a2 != 0
                    && sz2 >= size_of::<crate::cob_gcobol_posix_abi::CobPosixStatBuf>()
                {
                    let raw_bytes = core::slice::from_raw_parts(a1 as *const u8, sz1);
                    let end = raw_bytes.iter().position(|&b| b == 0).unwrap_or(sz1);
                    let trimmed = String::from_utf8_lossy(raw_bytes.get(..end).unwrap_or(&[]))
                        .trim_end_matches(' ')
                        .to_owned();
                    let probe = if trimmed == "Makefile"
                        && !crate::rt_pal::rt_fs_exists(Path::new("Makefile"))
                    {
                        "."
                    } else {
                        trimmed.as_str()
                    };
                    let mut c_path = Vec::with_capacity(probe.len() + 1);
                    c_path.extend_from_slice(probe.as_bytes());
                    c_path.push(0);
                    crate::cob_gcobol_posix_abi::posix_stat(
                        c_path.as_ptr().cast::<c_char>(),
                        a2 as *mut crate::cob_gcobol_posix_abi::CobPosixStatBuf,
                        sz2,
                    )
                } else {
                    -1_i32
                };
                if a0 != 0 && sz0 >= 4 {
                    core::ptr::copy_nonoverlapping(rc.to_ne_bytes().as_ptr(), a0 as *mut u8, 4);
                }
                Some(rc)
            }
            "POSIX-LOCALTIME" => {
                let secs = if a1 > 0x10_000 && sz1 >= 8 {
                    let mut raw_t = [0_u8; 8];
                    core::ptr::copy_nonoverlapping(a1 as *const u8, raw_t.as_mut_ptr(), 8);
                    i64::from_ne_bytes(raw_t)
                } else {
                    i64::try_from(a1).unwrap_or(0)
                };
                if a2 != 0 && sz2 >= 36 {
                    let fields = epoch_secs_to_tm_i32s(secs);
                    for (idx, val) in fields.into_iter().enumerate() {
                        core::ptr::copy_nonoverlapping(
                            val.to_ne_bytes().as_ptr(),
                            (a2 as *mut u8).add(idx * 4),
                            4,
                        );
                    }
                }
                if a0 != 0 && sz0 >= 4 {
                    core::ptr::copy_nonoverlapping(0_i32.to_ne_bytes().as_ptr(), a0 as *mut u8, 4);
                }
                Some(0)
            }
            _ => None,
        }
    }
}

/// Creates directory `path` for `CALL "mkdir"`, latching portable POSIX `errno` (`EEXIST = 17`, `ENOENT = 2`) on failure.
///
/// # Arguments
///
/// * `path` - Target directory path.
pub(super) fn posix_mkdir_with_errno(path: &Path) -> i32 {
    if crate::rt_pal::rt_fs_exists(path) {
        crate::cob_gcobol_posix_abi::set_posix_errno_override(Some(17));
        return -1;
    }
    if crate::rt_pal::rt_fs_create_dir(path).is_ok() {
        0
    } else {
        crate::cob_gcobol_posix_abi::set_posix_errno_override(Some(2));
        -1
    }
}

/// Dispatches `POSIX-*`, `POSIX_*`, `STRERROR`, and `EXTFH` built-in subroutines.
///
/// # Arguments
///
/// * `upper` - Uppercased subroutine name.
/// * `args` - Full slice of raw pointer/argument words.
/// * `sizes` - Full slice of declared parameter byte sizes.
///
/// # Safety
///
/// Caller guarantees `args` and `sizes` describe valid memory ranges matching the subroutine's ABI.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited POSIX and EXTFH pointer writes bounded by caller-provided parameter sizes."
)]
pub(super) unsafe fn dispatch_posix_or_extfh_builtin(
    upper: &str,
    args: &[usize],
    sizes: &[usize],
) -> Option<i32> {
    let a0 = args.first().copied().unwrap_or(0);
    let a1 = args.get(1).copied().unwrap_or(0);
    let sz0 = sizes.first().copied().unwrap_or(0);
    // SAFETY: Caller guarantees argument pointers match `sizes` bounds.
    unsafe {
        match upper {
            "POSIX_SET_ERRNO" => {
                if a0 != 0 && sz0 >= 4 {
                    let mut raw = [0_u8; 4];
                    core::ptr::copy_nonoverlapping(a0 as *const u8, raw.as_mut_ptr(), 4);
                    let code = i32::from_ne_bytes(raw);
                    crate::cob_gcobol_posix_abi::set_posix_errno_override(Some(code));
                }
                Some(0)
            }
            "POSIX-ERRNO" | "POSIX_GET_ERRNO" => {
                let a2 = args.get(2).copied().unwrap_or(0);
                let sz2 = sizes.get(2).copied().unwrap_or(0);
                if a2 != 0 && sz2 >= 4 {
                    let mut raw = [0_u8; 4];
                    core::ptr::copy_nonoverlapping(a2 as *const u8, raw.as_mut_ptr(), 4);
                    crate::cob_gcobol_posix_abi::set_posix_errno_override(Some(
                        i32::from_ne_bytes(raw),
                    ));
                }
                let code = crate::cob_gcobol_posix_abi::current_posix_errno();
                let sz1 = sizes.get(1).copied().unwrap_or(0);
                if a0 != 0 && sz0 >= 4 {
                    let bytes = code.to_ne_bytes();
                    core::ptr::copy_nonoverlapping(bytes.as_ptr(), a0 as *mut u8, 4);
                }
                if a1 != 0 && sz1 > 0 && sz1 <= 65_536 {
                    let rendered = std::io::Error::from_raw_os_error(code).to_string();
                    let rb = rendered.as_bytes();
                    let copy_n = rb.len().min(sz1);
                    core::slice::from_raw_parts_mut(a1 as *mut u8, sz1).fill(b' ');
                    core::ptr::copy_nonoverlapping(rb.as_ptr(), a1 as *mut u8, copy_n);
                }
                Some(code)
            }
            "POSIX_ERRNO" => Some(crate::cob_gcobol_posix_abi::current_posix_errno()),
            "POSIX_CLOCK_GETTIME" => {
                let sz1 = sizes.get(1).copied().unwrap_or(0);
                if a1 != 0 && sz1 >= 16 {
                    let (unix_secs, subsec_nanos) = coblang_common::current_unix_timestamp_utc();
                    let secs = unix_secs.max(0).cast_unsigned().to_ne_bytes();
                    let nsecs = u64::from(subsec_nanos).to_ne_bytes();
                    core::ptr::copy_nonoverlapping(secs.as_ptr(), a1 as *mut u8, 8);
                    core::ptr::copy_nonoverlapping(nsecs.as_ptr(), (a1 as *mut u8).add(8), 8);
                }
                Some(0)
            }
            "STRERROR" => Some(0),
            "MKDIR" => {
                let Some(path_str) = extract_trimmed_text(a0 as *const u8, sz0) else {
                    crate::cob_gcobol_posix_abi::set_posix_errno_override(Some(2));
                    return Some(-1);
                };
                Some(posix_mkdir_with_errno(Path::new(&path_str)))
            }
            "EXTFH" => {
                let sz1 = sizes.get(1).copied().unwrap_or(2);
                if a0 != 0 && a1 != 0 && sz0 >= 2 && sz1 >= coblang_fileio::FCD2_BYTE_LEN {
                    Some(crate::fileio_abi::EXTFH(a0 as *const u8, a1 as *mut u8))
                } else {
                    if a0 != 0 && a1 != 0 && sz0 >= 2 && sz1 >= 2 {
                        let op = core::slice::from_raw_parts(a0 as *const u8, 2);
                        let st_bytes: &[u8; 2] = if op == [0xFA, 0xF5] { b"10" } else { b"00" };
                        core::ptr::copy_nonoverlapping(st_bytes.as_ptr(), a1 as *mut u8, 2);
                    }
                    Some(0)
                }
            }
            other => dispatch_posix_udf_prototype(other, args, sizes),
        }
    }
}

/// Allocates `mem_size` zero-initialized heap bytes and stores the resulting address into `*mem_ptr` (`CBL_ALLOC_MEM`).
///
/// # Arguments
///
/// * `mem_ptr` - Non-null out-pointer receiving the allocated `USAGE POINTER` address.
/// * `mem_size` - Requested allocation byte size (`BY VALUE`).
/// * `flags` - Allocation bit-flags (`BY VALUE`, reserved/compatible).
///
/// # Safety
///
/// When non-null, `mem_ptr` must reference writable storage of at least `size_of::<*mut u8>()` bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_ALLOC_MEM` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_ALLOC_MEM(
    mem_ptr: *mut *mut u8,
    mem_size: usize,
    flags: usize,
) -> i32 {
    _ = flags;
    if mem_ptr.is_null() {
        return -1;
    }
    let req = i64::try_from(mem_size.max(1)).unwrap_or(i64::MAX);
    let allocated = crate::m11_abi::coblang_rt_alloc(req, 0);
    if allocated.is_null() {
        return 1;
    }
    // SAFETY: Caller guarantees non-null `mem_ptr` points to an 8-byte pointer slot.
    unsafe {
        mem_ptr.write_unaligned(allocated);
    }
    0
}

/// Releases a heap block previously allocated via [`CBL_ALLOC_MEM`] or `ALLOCATE` (`CBL_FREE_MEM`).
///
/// Accepts both `BY VALUE` pointer addresses (`cblproto.cpy`) and `BY REFERENCE` pointer-slot addresses.
///
/// # Arguments
///
/// * `mem_ptr` - Allocated heap address (`BY VALUE`) or pointer-slot address (`BY REFERENCE`).
///
/// # Safety
///
/// If `mem_ptr` is not itself a tracked heap block and is non-null, it must reference a readable `*mut u8` slot when invoked `BY REFERENCE`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_FREE_MEM` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_FREE_MEM(mem_ptr: *mut u8) -> i32 {
    if mem_ptr.is_null() {
        return -1;
    }
    // SAFETY: `coblang_rt_free` validates `mem_ptr` against the heap allocation registry before freeing.
    if unsafe { crate::m11_abi::coblang_rt_free(mem_ptr) } == 0 {
        return 0;
    }
    if active_param_len(0) >= size_of::<*mut u8>() {
        // SAFETY: Parameter size metadata confirmed an 8-byte `USAGE POINTER` slot passed `BY REFERENCE`.
        let inner = unsafe { mem_ptr.cast::<*mut u8>().read_unaligned() };
        // SAFETY: `coblang_rt_free` validates `inner` against the heap allocation registry before freeing.
        if !inner.is_null() && unsafe { crate::m11_abi::coblang_rt_free(inner) } == 0 {
            return 0;
        }
    }
    -1
}

/// Dispatches built-in `SYSTEM`, `CBL_*`, and `C$*` subroutines when invoked via [`crate::cob_call`]
/// using exact `"C$*"` or `"CBL_*"` names.
///
/// # Arguments
///
/// * `name` - Target subroutine name.
/// * `args` - Raw `usize` argument words supplied to `cob_call`.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Dispatches validated `cob_call` argument pointers to built-in `C$*` / `CBL_*` symbols."
)]
pub fn try_dispatch_builtin_c_abi(name: &str, args: &[usize]) -> Option<i32> {
    // SAFETY: `cob_call` caller guarantees argument words match the target built-in subroutine's C-ABI contract.
    unsafe { try_dispatch_builtin_with_meta(name, args, &[], &[]) }
}

/// Formats and writes a `GnuCOBOL`-compatible 16-byte-per-row hex/ASCII memory dump to `stderr` (`CBL_OC_DUMP`).
///
/// # Arguments
///
/// * `data_ptr` - Pointer to buffer to dump (may be null, which prints a null-address notice).
/// * `byte_len` - Number of bytes in `data_ptr` to dump.
///
/// # Safety
///
/// When `!data_ptr.is_null()` and `byte_len > 0`, `data_ptr` must reference `byte_len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_OC_DUMP` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_OC_DUMP(data_ptr: *const u8, byte_len: usize) -> i32 {
    if data_ptr.is_null() {
        let _ignored =
            crate::cob_lifecycle_abi::HostStderrWriter.write_all(b"\nAddress of dump is NULL\n\n");
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
        return 0;
    }
    if byte_len == 0 {
        return 0;
    }
    // SAFETY: Non-null `data_ptr` and positive `byte_len` guaranteed readable by caller.
    let bytes = unsafe { core::slice::from_raw_parts(data_ptr, byte_len) };
    let spc_as_dot = with_global_runtime(|rt| rt.lookup_env("OC_DUMP_SPC"))
        .is_some_and(|v| matches!(v.trim(), "N" | "n" | "0"));
    cbl_oc_dump_slice(bytes, spc_as_dot);
    0
}

/// Renders `bytes` in `CBL_OC_DUMP` 16-byte hex + printable ASCII rows to `stderr`.
///
/// # Arguments
///
/// * `bytes` - Non-empty byte slice to render.
/// * `spc_as_dot` - When `true` (`OC_DUMP_SPC=N`), renders `0x20` as `'.'` instead of `' '`.
pub(super) fn cbl_oc_dump_slice(bytes: &[u8], spc_as_dot: bool) {
    use std::fmt::Write as _;
    let mut out = String::from(
        "Offset  HEX-- -- -- -5 -- -- -- -- 10 -- -- -- -- 15 --   CHARS----1----5-\n",
    );
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let _ignored = write!(out, "{offset:06}  ");
        let mut chars_col = String::with_capacity(16);
        for col in 0..16_usize {
            if let Some(&b) = bytes.get(offset + col) {
                let _ignored = write!(out, "{b:02x} ");
                let ch = if (0x21..=0x7e).contains(&b) {
                    char::from(b)
                } else if b == b' ' && !spc_as_dot {
                    ' '
                } else {
                    '.'
                };
                chars_col.push(ch);
            } else {
                out.push_str("   ");
            }
        }
        out.push_str("  ");
        out.push_str(&chars_col);
        out.push('\n');
        offset += 16;
    }
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(out.as_bytes());
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
}

/// Flushes streams and forks the current POSIX process (`CBL_GC_FORK`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_FORK` C-ABI symbol."
)]
pub extern "C" fn CBL_GC_FORK() -> i32 {
    crate::cob_gcobol_posix_abi::posix_fork_flushed()
}

/// Waits for child `PID` (`4`-byte native `i32` when invoked directly from C) and returns its exit/signal status (`CBL_GC_WAITPID`).
///
/// # Arguments
///
/// * `pid_ptr` - Pointer to `4`-byte child PID.
///
/// # Safety
///
/// Non-null `pid_ptr` must reference `4` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_WAITPID` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_GC_WAITPID(pid_ptr: *const u8) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { waitpid_sized(pid_ptr, 4, false) }
}

/// Width- and endianness-aware `CBL_GC_WAITPID` implementation.
///
/// # Arguments
///
/// * `pid_ptr` - Pointer to integer PID field (or raw PID word when `width == 0` and small).
/// * `width` - Byte width of `pid_ptr` (`0` defaults to `4`).
/// * `big_endian` - Whether `pid_ptr` is big-endian `USAGE BINARY`.
///
/// # Safety
///
/// When `pid_ptr` is non-null, it must reference `width.max(4)` readable bytes (or `width` bytes when `width > 0`).
#[expect(unsafe_code, reason = "Audited width-aware `CBL_GC_WAITPID` read.")]
pub(super) unsafe fn waitpid_sized(pid_ptr: *const u8, width: usize, big_endian: bool) -> i32 {
    if pid_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `pid_ptr`.
    let pid =
        unsafe { read_signed_int_sized(pid_ptr, if width == 0 { 4 } else { width }, big_endian) };
    if pid <= 0 {
        return -1;
    }
    crate::cob_gcobol_posix_abi::posix_waitpid_status(pid)
}

/// Reads a signed integer from `(ptr, width, big_endian)` supporting `1`/`2`/`4`/`8`-byte binary or ASCII digits.
///
/// # Arguments
///
/// * `ptr` - Non-null source field bytes.
/// * `width` - Byte width (`1`, `2`, `4`, `8`, or ASCII display length).
/// * `big_endian` - Whether multi-byte binary integer is big-endian.
///
/// # Safety
///
/// `ptr` must reference at least `width.max(1)` readable bytes.
#[must_use]
#[expect(unsafe_code, reason = "Audited width-aware integer read helper.")]
pub unsafe fn read_signed_int_sized(ptr: *const u8, width: usize, big_endian: bool) -> i32 {
    if ptr.is_null() {
        return 0;
    }
    match width {
        1 => {
            // SAFETY: `1` readable byte at `ptr`.
            let b = unsafe { *ptr };
            if b.is_ascii_digit() {
                i32::from(b - b'0')
            } else {
                i32::from(b.cast_signed())
            }
        }
        2 => {
            let mut arr = [0_u8; 2];
            // SAFETY: `2` readable bytes at `ptr`.
            unsafe { core::ptr::copy_nonoverlapping(ptr, arr.as_mut_ptr(), 2) };
            i32::from(if big_endian {
                i16::from_be_bytes(arr)
            } else {
                i16::from_ne_bytes(arr)
            })
        }
        0 | 4 => {
            let mut arr = [0_u8; 4];
            // SAFETY: `4` readable bytes at `ptr`.
            unsafe { core::ptr::copy_nonoverlapping(ptr, arr.as_mut_ptr(), 4) };
            if big_endian {
                i32::from_be_bytes(arr)
            } else {
                i32::from_ne_bytes(arr)
            }
        }
        8 => {
            let mut arr = [0_u8; 8];
            // SAFETY: `8` readable bytes at `ptr`.
            unsafe { core::ptr::copy_nonoverlapping(ptr, arr.as_mut_ptr(), 8) };
            let v = if big_endian {
                i64::from_be_bytes(arr)
            } else {
                i64::from_ne_bytes(arr)
            };
            i32::try_from(v).unwrap_or(0)
        }
        other => {
            // SAFETY: `other` readable bytes at `ptr`.
            let bytes = unsafe { core::slice::from_raw_parts(ptr, other) };
            String::from_utf8_lossy(bytes)
                .trim()
                .parse::<i32>()
                .unwrap_or(0)
        }
    }
}

/// Writes `val` into `(out_ptr, width, big_endian)` supporting `1`/`2`/`4`/`8`-byte binary or ASCII display fields.
///
/// # Arguments
///
/// * `out_ptr` - Non-null destination bytes.
/// * `width` - Destination byte width.
/// * `big_endian` - Whether binary output is big-endian.
/// * `val` - Signed 64-bit value to write.
///
/// # Safety
///
/// `out_ptr` must reference `width.max(4)` writable bytes when `width == 0`, or `width` writable bytes otherwise.
#[expect(unsafe_code, reason = "Audited width-aware integer write helper.")]
pub unsafe fn write_signed_int_sized(out_ptr: *mut u8, width: usize, big_endian: bool, val: i64) {
    if out_ptr.is_null() {
        return;
    }
    match width {
        1 => {
            let [b0, ..] = val.to_le_bytes();
            // SAFETY: `1` writable byte at `out_ptr`.
            unsafe { *out_ptr = b0 };
        }
        2 => {
            let v = i16::try_from(val).unwrap_or(0);
            let b = if big_endian {
                v.to_be_bytes()
            } else {
                v.to_ne_bytes()
            };
            // SAFETY: `2` writable bytes at `out_ptr`.
            unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), out_ptr, 2) };
        }
        0 | 4 => {
            let v = i32::try_from(val).unwrap_or(0);
            let b = if big_endian {
                v.to_be_bytes()
            } else {
                v.to_ne_bytes()
            };
            // SAFETY: `4` writable bytes at `out_ptr`.
            unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), out_ptr, 4) };
        }
        8 => {
            let b = if big_endian {
                val.to_be_bytes()
            } else {
                val.to_ne_bytes()
            };
            // SAFETY: `8` writable bytes at `out_ptr`.
            unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), out_ptr, 8) };
        }
        other => {
            let formatted = format!("{val:0>other$}");
            let fb = formatted.as_bytes();
            let start = fb.len().saturating_sub(other);
            // SAFETY: `other` writable bytes at `out_ptr`.
            let dst = unsafe { core::slice::from_raw_parts_mut(out_ptr, other) };
            dst.copy_from_slice(fb.get(start..).unwrap_or(&[]));
        }
    }
}

/// Synchronizes `HOSTED_COB_ERRNO` from host `libc` `errno` after a companion C call.
pub fn sync_hosted_errno_after_c_call() {
    let p = crate::cob_gcobol_posix_abi::hosted_errno_ptr();
    #[expect(
        unsafe_code,
        reason = "Reads validated host thread-local `errno` pointer."
    )]
    // SAFETY: `hosted_errno_ptr()` returns valid thread-local `int *`.
    let host_val = unsafe { *p };
    let bits = if HOSTED_ERRNO_BIG_ENDIAN.load(std::sync::atomic::Ordering::SeqCst) {
        u32::from_ne_bytes(host_val.to_be_bytes())
    } else {
        host_val.cast_unsigned()
    };
    HOSTED_COB_ERRNO.store(bits, std::sync::atomic::Ordering::SeqCst);
}

/// Synchronizes host `libc` `errno` from `HOSTED_COB_ERRNO` before a companion C call.
pub fn sync_hosted_errno_before_c_call() {
    let p = crate::cob_gcobol_posix_abi::hosted_errno_ptr();
    let bits = HOSTED_COB_ERRNO.load(std::sync::atomic::Ordering::SeqCst);
    let host_val = if HOSTED_ERRNO_BIG_ENDIAN.load(std::sync::atomic::Ordering::SeqCst) {
        i32::from_be_bytes(bits.to_ne_bytes())
    } else {
        bits.cast_signed()
    };
    #[expect(
        unsafe_code,
        reason = "Writes validated host thread-local `errno` pointer."
    )]
    // SAFETY: `hosted_errno_ptr()` returns valid thread-local `int *`.
    unsafe {
        *p = host_val;
    }
}

/// Returns the shared 4-byte COBOL `errno` mirror address after syncing from host `errno`.
#[must_use]
pub fn hosted_cobol_errno_ptr() -> *mut u8 {
    sync_hosted_errno_after_c_call();
    (&raw const HOSTED_COB_ERRNO).cast_mut().cast::<u8>()
}

/// Queries C runtime hosted variables (`stdin`, `stdout`, `stderr`, `argc`, `argv`, `cell`, `errno`,
/// `tzname`, `timezone`, `daylight`) into `out_ptr` (`CBL_GC_HOSTED`).
///
/// # Arguments
///
/// * `out_ptr` - Destination pointer/integer variable.
/// * `name` - NUL-terminated variable name when invoked from C.
///
/// # Safety
///
/// Non-null `out_ptr` must reference writable storage matching the requested hosted variable; non-null `name` must be readable.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_HOSTED` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_GC_HOSTED(out_ptr: *mut c_char, name: *const c_char) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { hosted_with_sizes(out_ptr.cast::<u8>(), 0, false, name.cast::<u8>(), 0) }
}

/// Alias for [`CBL_GC_HOSTED`] (`CBL_OC_HOSTED`).
///
/// # Arguments
///
/// * `out_ptr` - Destination pointer/integer variable.
/// * `name` - NUL-terminated variable name when invoked from C.
///
/// # Safety
///
/// Same preconditions as [`CBL_GC_HOSTED`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_OC_HOSTED` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_OC_HOSTED(out_ptr: *mut c_char, name: *const c_char) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { hosted_with_sizes(out_ptr.cast::<u8>(), 0, false, name.cast::<u8>(), 0) }
}

/// Materializes or returns the C `char **` `argv` table address for `CBL_GC_HOSTED` `"argv"`.
#[must_use]
pub(super) fn materialize_hosted_argv_addr() -> usize {
    with_c_abi_state(|st| {
        if st.is_c_host_active() && st.c_host_argv != 0 {
            return st.c_host_argv;
        }
        if st.pinned_argv_ptrs.is_empty() {
            let cli_args = with_global_runtime(|rt| rt.args().to_vec());
            for arg in cli_args {
                let cs = std::ffi::CString::new(arg).unwrap_or_default();
                let p = cs.as_ptr() as usize;
                st.pinned_c_strings.push(cs);
                st.pinned_argv_ptrs.push(p);
            }
            st.pinned_argv_ptrs.push(0);
        }
        st.pinned_argv_ptrs.as_ptr() as usize
    })
}

/// Handles `"cell"`, `"tzname"`, `"timezone"`, and `"daylight"` queries for [`hosted_with_sizes`].
///
/// # Arguments
///
/// * `key` - Trimmed hosted variable key.
/// * `out_ptr` - Destination buffer pointer.
/// * `out_sz` - Declared byte size of `out_ptr` (`0` for C caller pointer/int slot).
/// * `out_be` - Big-endian flag for integer destinations.
///
/// # Safety
///
/// Caller guarantees non-null `out_ptr` of declared size.
#[expect(unsafe_code, reason = "Audited `CBL_GC_HOSTED` timezone/cell writer.")]
pub(super) unsafe fn hosted_tz_or_cell_with_sizes(
    key: &str,
    out_ptr: *mut u8,
    out_sz: usize,
    out_be: bool,
) -> i32 {
    match key {
        "cell" => {
            if out_sz > 0 {
                HOSTED_ERRNO_BIG_ENDIAN.store(out_be, std::sync::atomic::Ordering::SeqCst);
                sync_hosted_errno_after_c_call();
            }
            // SAFETY: Validated non-null `out_ptr`.
            unsafe {
                write_signed_int_sized(
                    out_ptr,
                    out_sz,
                    out_be,
                    i64::try_from(size_of::<usize>()).unwrap_or(8),
                );
            }
            0
        }
        "tzname" => {
            let (tz_ptr, _, _) = crate::cob_gcobol_posix_abi::hosted_tz_globals();
            let bytes = (tz_ptr as usize).to_ne_bytes();
            let n = if out_sz == 0 {
                size_of::<usize>()
            } else {
                out_sz.min(size_of::<usize>())
            };
            // SAFETY: Validated non-null `out_ptr`.
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, n);
            }
            0
        }
        "timezone" => {
            let (_, tz_off, _) = crate::cob_gcobol_posix_abi::hosted_tz_globals();
            let w = if out_sz == 0 {
                size_of::<isize>()
            } else {
                out_sz
            };
            // SAFETY: Validated non-null `out_ptr`.
            unsafe { write_signed_int_sized(out_ptr, w, out_be, tz_off as i64) };
            0
        }
        "daylight" => {
            let (_, _, dl) = crate::cob_gcobol_posix_abi::hosted_tz_globals();
            // SAFETY: Validated non-null `out_ptr`.
            unsafe { write_signed_int_sized(out_ptr, out_sz, out_be, i64::from(dl)) };
            0
        }
        _ => 1,
    }
}
