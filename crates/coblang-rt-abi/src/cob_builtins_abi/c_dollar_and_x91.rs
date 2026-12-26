//! Cohesive `c_dollar_and_x91` submodule for `cob_builtins_abi`.

use super::cbl_file_ops::extract_trimmed_text;

use super::proc_tty_and_getopt::{hosted_tz_or_cell_with_sizes, materialize_hosted_argv_addr};

use super::{
    COB_X91_FILE_BRIDGE_MAGIC, CobX91FileBridge, GETOPT_LONGOPT_RECORD_BYTES, GetoptCursorState,
    GetoptOutputSlices, HOSTED_ERRNO_BIG_ENDIAN, PENDING_X91_INSTAB_FIX, ParsedLongOpt,
    hosted_cobol_errno_ptr, read_signed_int_sized, refresh_open_x91_line_seq_file,
    sync_hosted_errno_after_c_call, write_signed_int_sized,
};

use crate::cob_lifecycle_abi::with_c_abi_state;

use coblang_rt_core::accept_env::EnvDisplayTarget;

use coblang_rt_core::with_global_runtime;

use std::ffi::c_char;

#[cfg(unix)]
use std::fs;

use std::io::Write;

use std::path::Path;

/// Resolves `CBL_GC_HOSTED` with explicit `out_sz` / `out_be` / `name_sz` metadata.
///
/// # Arguments
///
/// * `out_ptr` - Destination pointer or integer buffer.
/// * `out_sz` - Declared byte size of `out_ptr` (`0` for C caller pointer/int slot).
/// * `out_be` - Big-endian flag for integer destinations.
/// * `name_ptr` - Requested variable name buffer.
/// * `name_sz` - Declared byte length of `name_ptr` (`0` for NUL-terminated C string).
///
/// # Safety
///
/// Non-null `out_ptr` and `name_ptr` must reference valid storage of their declared sizes.
#[expect(unsafe_code, reason = "Audited `CBL_GC_HOSTED` pointer/scalar writer.")]
pub unsafe fn hosted_with_sizes(
    out_ptr: *mut u8,
    out_sz: usize,
    out_be: bool,
    name_ptr: *const u8,
    name_sz: usize,
) -> i32 {
    if out_ptr.is_null() || name_ptr.is_null() {
        return 1;
    }
    // SAFETY: Validated via `extract_trimmed_text`.
    let Some(key) = (unsafe { extract_trimmed_text(name_ptr, name_sz) }) else {
        return 1;
    };
    let write_ptr_slot = |addr: usize| {
        let bytes = addr.to_ne_bytes();
        let n = if out_sz == 0 {
            size_of::<usize>()
        } else {
            out_sz.min(size_of::<usize>())
        };
        // SAFETY: Validated non-null `out_ptr` of pointer width.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, n);
        }
    };
    match key.trim() {
        "stdin" => {
            write_ptr_slot(crate::cob_gcobol_posix_abi::hosted_stdio_ptr(
                crate::cob_gcobol_posix_abi::HostedStdioKind::Stdin,
            ) as usize);
            0
        }
        "stdout" => {
            write_ptr_slot(crate::cob_gcobol_posix_abi::hosted_stdio_ptr(
                crate::cob_gcobol_posix_abi::HostedStdioKind::Stdout,
            ) as usize);
            0
        }
        "stderr" => {
            write_ptr_slot(crate::cob_gcobol_posix_abi::hosted_stdio_ptr(
                crate::cob_gcobol_posix_abi::HostedStdioKind::Stderr,
            ) as usize);
            0
        }
        "errno" => {
            let ptr_addr = if out_sz > 0 {
                hosted_cobol_errno_ptr() as usize
            } else {
                crate::cob_gcobol_posix_abi::hosted_errno_ptr() as usize
            };
            write_ptr_slot(ptr_addr);
            0
        }
        "argc" => {
            if out_sz > 0 {
                HOSTED_ERRNO_BIG_ENDIAN.store(out_be, std::sync::atomic::Ordering::SeqCst);
                sync_hosted_errno_after_c_call();
            }
            let argc_val = with_c_abi_state(|st| {
                if st.is_c_host_active() {
                    i64::from(st.c_host_argc)
                } else {
                    with_global_runtime(|rt| i64::try_from(rt.args().len()).unwrap_or(0))
                }
            });
            // SAFETY: Validated non-null `out_ptr`.
            unsafe { write_signed_int_sized(out_ptr, out_sz, out_be, argc_val) };
            0
        }
        "argv" => {
            write_ptr_slot(materialize_hosted_argv_addr());
            0
        }
        other => {
            // SAFETY: Forwarded from caller preconditions.
            unsafe { hosted_tz_or_cell_with_sizes(other, out_ptr, out_sz, out_be) }
        }
    }
}

/// Returns the process-wide [`GetoptCursorState`] mutex.
pub(super) fn getopt_cursor_mutex() -> &'static std::sync::Mutex<GetoptCursorState> {
    /// Singleton mutex holding [`GetoptCursorState`].
    static CURSOR: std::sync::OnceLock<std::sync::Mutex<GetoptCursorState>> =
        std::sync::OnceLock::new();
    CURSOR.get_or_init(|| std::sync::Mutex::new(GetoptCursorState::default()))
}

/// Clean-room `CBL_GC_GETOPT` C-ABI entrypoint.
///
/// # Arguments
///
/// * `so` - Short-options string buffer.
/// * `lo` - Long-options table (`N * 38` bytes).
/// * `longind` - Output long-option index buffer.
/// * `long_only` - Non-zero for `getopt_long_only` mode.
/// * `ret_char` - `4`-byte output `RETURN-CHAR` buffer.
/// * `opt_val` - Output option-argument buffer.
///
/// # Safety
///
/// Non-null pointers must reference valid readable/writable buffers.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_GC_GETOPT` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_GC_GETOPT(
    so: *const u8,
    lo: *const u8,
    longind: *mut u8,
    long_only: i32,
    ret_char: *mut u8,
    opt_val: *mut u8,
) -> i32 {
    let raw_args = [
        so as usize,
        lo as usize,
        longind as usize,
        usize::try_from(long_only).unwrap_or(1),
        ret_char as usize,
        opt_val as usize,
    ];
    // SAFETY: Forwarded from C caller preconditions.
    unsafe { getopt_with_meta(&raw_args, &[0, 0, 4, 0, 4, 256], &[0; 6]) }
}

/// Parses `38`-byte COBOL `OPTIONRECORD` entries from `longopts_ptr[..longopts_len]`.
///
/// # Arguments
///
/// * `longopts_ptr` - Pointer to `OPTIONRECORD` table.
/// * `longopts_len` - Byte length of `longopts_ptr`.
///
/// # Safety
///
/// Non-null `longopts_ptr` must reference `longopts_len` readable bytes.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Reads validated `38`-byte `OPTIONRECORD` entries."
)]
pub unsafe fn parse_getopt_long_table(
    longopts_ptr: *const u8,
    longopts_len: usize,
) -> Vec<ParsedLongOpt> {
    let mut long_opts = Vec::new();
    if longopts_ptr.is_null() || longopts_len < GETOPT_LONGOPT_RECORD_BYTES {
        return long_opts;
    }
    let rec_count = longopts_len / GETOPT_LONGOPT_RECORD_BYTES;
    for idx in 0..rec_count {
        // SAFETY: Bounded within `longopts_len` bytes at `longopts_ptr`.
        let rec = unsafe {
            core::slice::from_raw_parts(
                longopts_ptr.add(idx * GETOPT_LONGOPT_RECORD_BYTES),
                GETOPT_LONGOPT_RECORD_BYTES,
            )
        };
        let raw_name = rec.get(..25).unwrap_or(&[]);
        let clean_end = raw_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(raw_name.len());
        let name = String::from_utf8_lossy(raw_name.get(..clean_end).unwrap_or(&[]))
            .trim_end_matches(' ')
            .to_owned();
        if name.is_empty() {
            break;
        }
        let hv_byte = rec.get(25).copied().unwrap_or(b'0');
        let has_val = if hv_byte >= b'0' {
            hv_byte - b'0'
        } else {
            hv_byte
        };
        // SAFETY: Unaligned `usize` pointer at bytes `26..26 + size_of::<usize>()`.
        let val_ptr = unsafe { core::ptr::read_unaligned(rec.as_ptr().add(26).cast::<usize>()) };
        let mut val_bytes = [b' '; 4];
        for (d, &s) in val_bytes
            .iter_mut()
            .zip(rec.iter().skip(26 + size_of::<usize>()))
        {
            *d = s;
        }
        long_opts.push(ParsedLongOpt {
            name,
            has_val,
            val_ptr,
            val_bytes,
        });
    }
    long_opts
}

impl GetoptOutputSlices {
    /// Writes `fill_rc` into `retchar_ptr` and `opt_arg` into `optval_ptr`, returning `true` on truncation.
    ///
    /// # Arguments
    ///
    /// * `fill_rc` - `4`-byte `RETURN-CHAR` payload.
    /// * `opt_arg` - Optional parsed option-argument text.
    ///
    /// # Safety
    ///
    /// Non-null `retchar_ptr` and `optval_ptr` must reference writable buffers of their declared sizes.
    #[expect(
        unsafe_code,
        reason = "Writes bounded `RETURN-CHAR` and `OPT-VAL` slices."
    )]
    pub(super) unsafe fn write_outputs(&self, fill_rc: [u8; 4], opt_arg: Option<&str>) -> bool {
        if !self.retchar_ptr.is_null() {
            // SAFETY: `self.retchar_len` writable bytes at `self.retchar_ptr`.
            let dst_rc =
                unsafe { core::slice::from_raw_parts_mut(self.retchar_ptr, self.retchar_len) };
            dst_rc.fill(b' ');
            for (d, &s) in dst_rc.iter_mut().zip(fill_rc.iter()) {
                *d = s;
            }
        }
        let mut truncated = false;
        if !self.optval_ptr.is_null() && self.optval_len > 0 {
            // SAFETY: `self.optval_len` writable bytes at `self.optval_ptr`.
            let dst_ov =
                unsafe { core::slice::from_raw_parts_mut(self.optval_ptr, self.optval_len) };
            dst_ov.fill(b' ');
            if let Some(val_s) = opt_arg {
                let vb = val_s.as_bytes();
                if vb.len() > self.optval_len {
                    truncated = true;
                }
                for (d, &s) in dst_ov.iter_mut().zip(vb.iter()) {
                    *d = s;
                }
            }
        }
        truncated
    }
}

/// Metadata-aware `CBL_GC_GETOPT` implementation (`prog`..`prog5` conformance).
///
/// # Arguments
///
/// * `args` - Six raw parameter words `[so, lo, longind, long_only, ret_char, opt_val]`.
/// * `sizes` - Declared parameter byte sizes.
/// * `be_flags` - Per-parameter big-endian binary flags.
///
/// # Safety
///
/// Caller guarantees `args` and `sizes` describe valid memory ranges.
#[expect(
    unsafe_code,
    reason = "Audited `CBL_GC_GETOPT` option parser and bounded buffer writes."
)]
pub unsafe fn getopt_with_meta(args: &[usize], sizes: &[usize], be_flags: &[u8]) -> i32 {
    if args.len() < 6 {
        return -1;
    }
    let shortopts_ptr = args.first().copied().unwrap_or(0) as *const u8;
    let longopts_ptr = args.get(1).copied().unwrap_or(0) as *const u8;
    let longonly_raw = args.get(3).copied().unwrap_or(0);
    let shortopts_len = sizes.first().copied().unwrap_or(0);
    let longopts_len = sizes.get(1).copied().unwrap_or(0);
    let longonly_len = sizes.get(3).copied().unwrap_or(0);
    let longonly_be = be_flags.get(3).copied().unwrap_or(0) != 0;
    let outs = GetoptOutputSlices {
        longind_ptr: args.get(2).copied().unwrap_or(0) as *mut u8,
        longind_len: sizes.get(2).copied().unwrap_or(0),
        longind_be: be_flags.get(2).copied().unwrap_or(0) != 0,
        retchar_ptr: args.get(4).copied().unwrap_or(0) as *mut u8,
        retchar_len: sizes.get(4).copied().unwrap_or(4).max(1),
        optval_ptr: args.get(5).copied().unwrap_or(0) as *mut u8,
        optval_len: sizes.get(5).copied().unwrap_or(0),
    };

    if !longopts_ptr.is_null()
        && longopts_len > 0
        && !longopts_len.is_multiple_of(GETOPT_LONGOPT_RECORD_BYTES)
    {
        let loc_prefix = crate::cob_lifecycle_abi::current_runtime_file_line()
            .map_or_else(String::new, |l| format!("{l}: "));
        let _ignored = writeln!(
            crate::cob_lifecycle_abi::HostStderrWriter,
            "libcob: {loc_prefix}error: call to CBL_GC_GETOPT with wrong longoption size"
        );
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
        with_global_runtime(|rt| rt.set_return_code(1));
        crate::cob_lifecycle_abi::cob_stop_run(1);
        return -1;
    }

    let long_only = if longonly_len == 0 || longonly_raw < 4096 {
        longonly_raw != 0 && longonly_raw != usize::from(b'0')
    } else {
        // SAFETY: Addressable `LONG-ONLY` buffer of `longonly_len` bytes.
        unsafe { read_signed_int_sized(longonly_raw as *const u8, longonly_len, longonly_be) != 0 }
    };

    // SAFETY: `shortopts_ptr` with `shortopts_len` hint; `longopts_ptr` with `longopts_len`.
    let so_str = unsafe { extract_trimmed_text(shortopts_ptr, shortopts_len) }.unwrap_or_default();
    // SAFETY: Validated `longopts_len` multiple of `38`.
    let long_opts = unsafe { parse_getopt_long_table(longopts_ptr, longopts_len) };

    let cli_args = with_global_runtime(|rt| rt.args().to_vec());
    let prog_basename = cli_args
        .first()
        .and_then(|s| Path::new(s).file_name())
        .map_or_else(
            || String::from("prog"),
            |os| os.to_string_lossy().into_owned(),
        );

    let mut cur = getopt_cursor_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cur.arg_idx == 0 || cur.argv_snapshot != cli_args {
        cur.argv_snapshot.clone_from(&cli_args);
        cur.arg_idx = 1;
        cur.short_pos = 0;
    }

    while cur.arg_idx < cur.argv_snapshot.len() {
        let token = cur
            .argv_snapshot
            .get(cur.arg_idx)
            .cloned()
            .unwrap_or_default();
        if cur.short_pos == 0 {
            if token == "--" {
                cur.arg_idx = 0;
                drop(cur);
                // SAFETY: Validated `outs` buffers.
                let _ignored = unsafe { outs.write_outputs(*b"    ", None) };
                return -1;
            }
            if !token.starts_with('-') || token == "-" {
                cur.arg_idx += 1;
                continue;
            }
        }

        let try_long = cur.short_pos == 0
            && !long_opts.is_empty()
            && (token.starts_with("--") || (long_only && token.len() > 2));
        if try_long
            && let Some(rc) =
                // SAFETY: Validated `outs` buffers and `VALPOINT` slots.
                unsafe {
                    try_step_getopt_long(&token, &prog_basename, &long_opts, &mut cur, &outs)
                }
        {
            return rc;
        }
        // SAFETY: Validated `outs` buffers.
        return unsafe { step_getopt_short(&token, so_str.as_bytes(), &mut cur, &outs) };
    }

    cur.arg_idx = 0;
    cur.short_pos = 0;
    drop(cur);
    // SAFETY: Validated `outs` buffers.
    let _ignored = unsafe { outs.write_outputs(*b"    ", None) };
    -1
}

/// Attempts to match `token` against `long_opts`, returning `Some(return_code)` when handled.
///
/// # Arguments
///
/// * `token` - Current command-line argument token.
/// * `prog_basename` - Program basename for ambiguity diagnostics.
/// * `long_opts` - Parsed long-option descriptors.
/// * `cur` - Mutable [`GetoptCursorState`].
/// * `outs` - Output buffer descriptors.
///
/// # Safety
///
/// Caller upholds [`GetoptOutputSlices`] and `VALPOINT` pointer validity.
#[expect(
    unsafe_code,
    reason = "Writes `LONGIND`, `VALPOINT`, and `OPT-VAL` outputs."
)]
pub(super) unsafe fn try_step_getopt_long(
    token: &str,
    prog_basename: &str,
    long_opts: &[ParsedLongOpt],
    cur: &mut GetoptCursorState,
    outs: &GetoptOutputSlices,
) -> Option<i32> {
    use std::fmt::Write as _;

    let prefix = if token.starts_with("--") { "--" } else { "-" };
    let body = token.strip_prefix(prefix).unwrap_or("");
    let (opt_key, inline_val) = match body.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (body, None),
    };
    let exact_hit = long_opts
        .iter()
        .enumerate()
        .find(|(_, o)| o.name == opt_key);
    let matched: Result<Option<(usize, &ParsedLongOpt)>, Vec<&str>> = exact_hit.map_or_else(
        || {
            let pfx_hits: Vec<(usize, &ParsedLongOpt)> = long_opts
                .iter()
                .enumerate()
                .filter(|(_, o)| o.name.starts_with(opt_key))
                .collect();
            match pfx_hits.len() {
                0 => Ok(None),
                1 => Ok(pfx_hits.into_iter().next()),
                _ => Err(pfx_hits.into_iter().map(|(_, o)| o.name.as_str()).collect()),
            }
        },
        |pair| Ok(Some(pair)),
    );
    match matched {
        Err(possibilities) => {
            cur.arg_idx += 1;
            let mut msg =
                format!("{prog_basename}: option '{prefix}{opt_key}' is ambiguous; possibilities:");
            for p in possibilities {
                let _ignored = write!(msg, " '--{p}'");
            }
            let _ignored = writeln!(crate::cob_lifecycle_abi::HostStderrWriter, "{msg}");
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
            // SAFETY: Forwarded from `outs` caller contract.
            let _ignored = unsafe { outs.write_outputs(*b"?   ", None) };
            Some(i32::from(b'?'))
        }
        Ok(Some((li_idx, lopt))) => {
            cur.arg_idx += 1;
            let opt_arg = match lopt.has_val {
                1 => {
                    if let Some(v) = inline_val {
                        Some(v.to_owned())
                    } else if cur.arg_idx < cur.argv_snapshot.len() {
                        let nxt = cur
                            .argv_snapshot
                            .get(cur.arg_idx)
                            .cloned()
                            .unwrap_or_default();
                        cur.arg_idx += 1;
                        Some(nxt)
                    } else {
                        // SAFETY: Forwarded from `outs` caller contract.
                        let _ignored = unsafe { outs.write_outputs(*b"?   ", None) };
                        return Some(i32::from(b'?'));
                    }
                }
                2 => inline_val.map(str::to_owned),
                _ => None,
            };
            if !outs.longind_ptr.is_null() {
                // SAFETY: Validated non-null `longind_ptr`.
                unsafe {
                    write_signed_int_sized(
                        outs.longind_ptr,
                        outs.longind_len,
                        outs.longind_be,
                        i64::try_from(li_idx).unwrap_or(0),
                    );
                }
            }
            if lopt.val_ptr != 0 {
                // SAFETY: Caller installed valid 4-byte `VALPOINT` address.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        lopt.val_bytes.as_ptr(),
                        lopt.val_ptr as *mut u8,
                        4,
                    );
                }
                // SAFETY: Forwarded from `outs` caller contract.
                let trunc = unsafe { outs.write_outputs(*b"    ", opt_arg.as_deref()) };
                return Some(if trunc { 2 } else { 0 });
            }
            // SAFETY: Forwarded from `outs` caller contract.
            let trunc = unsafe { outs.write_outputs(lopt.val_bytes, opt_arg.as_deref()) };
            let [val_b0, ..] = lopt.val_bytes;
            Some(if trunc { 2 } else { i32::from(val_b0) })
        }
        Ok(None) if token.starts_with("--") => {
            cur.arg_idx += 1;
            // SAFETY: Forwarded from `outs` caller contract.
            let _ignored = unsafe { outs.write_outputs(*b"?   ", None) };
            Some(i32::from(b'?'))
        }
        Ok(None) => None,
    }
}

/// Parses one short-option character from `token`, returning its `CBL_GC_GETOPT` status code.
///
/// # Arguments
///
/// * `token` - Current command-line argument token.
/// * `so_bytes` - Short-option specification bytes.
/// * `cur` - Mutable [`GetoptCursorState`].
/// * `outs` - Output buffer descriptors.
///
/// # Safety
///
/// Caller upholds [`GetoptOutputSlices`] pointer validity.
#[expect(
    unsafe_code,
    reason = "Writes bounded short-option outputs via `GetoptOutputSlices`."
)]
pub(super) unsafe fn step_getopt_short(
    token: &str,
    so_bytes: &[u8],
    cur: &mut GetoptCursorState,
    outs: &GetoptOutputSlices,
) -> i32 {
    let bytes = token.as_bytes();
    let pos = if cur.short_pos == 0 { 1 } else { cur.short_pos };
    let ch = bytes.get(pos).copied().unwrap_or(b'?');
    let Some(so_pos) = so_bytes.iter().position(|&b| b == ch && b != b':') else {
        if pos + 1 < bytes.len() {
            cur.short_pos = pos + 1;
        } else {
            cur.arg_idx += 1;
            cur.short_pos = 0;
        }
        // SAFETY: Forwarded from `outs` caller contract.
        let _ignored = unsafe { outs.write_outputs(*b"?   ", None) };
        return i32::from(b'?');
    };
    let colon1 = so_bytes.get(so_pos + 1).copied() == Some(b':');
    let colon2 = colon1 && so_bytes.get(so_pos + 2).copied() == Some(b':');
    let opt_arg = if colon2 {
        let rem = token.get(pos + 1..).unwrap_or("");
        cur.arg_idx += 1;
        cur.short_pos = 0;
        (!rem.is_empty()).then(|| rem.to_owned())
    } else if colon1 {
        let rem = token.get(pos + 1..).unwrap_or("");
        cur.arg_idx += 1;
        cur.short_pos = 0;
        if rem.is_empty() {
            if cur.arg_idx < cur.argv_snapshot.len() {
                let nxt = cur
                    .argv_snapshot
                    .get(cur.arg_idx)
                    .cloned()
                    .unwrap_or_default();
                cur.arg_idx += 1;
                Some(nxt)
            } else {
                let err_ch = if so_bytes.first().copied() == Some(b':') {
                    b':'
                } else {
                    b'?'
                };
                // SAFETY: Forwarded from `outs` caller contract.
                let _ignored = unsafe { outs.write_outputs([err_ch, b' ', b' ', b' '], None) };
                return i32::from(err_ch);
            }
        } else {
            Some(rem.to_owned())
        }
    } else {
        if pos + 1 < bytes.len() {
            cur.short_pos = pos + 1;
        } else {
            cur.arg_idx += 1;
            cur.short_pos = 0;
        }
        None
    };
    // SAFETY: Forwarded from `outs` caller contract.
    let trunc = unsafe { outs.write_outputs([ch, b' ', b' ', b' '], opt_arg.as_deref()) };
    if trunc { 2 } else { i32::from(ch) }
}

/// Registers, queries, or removes a run-unit exit procedure (`CBL_EXIT_PROC`).
///
/// # Arguments
///
/// * `flag` - Pointer to `1`-byte operation code (`0`=install default `64`, `1`=uninstall, `2`=query priority, `3`=install/update priority).
/// * `proc_param` - Pointer to `8`-byte `PROGRAM-POINTER` or `9`-byte `(proc_ptr, priority)` block.
///
/// # Safety
///
/// Non-null `flag` and `proc_param` must reference valid storage.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_EXIT_PROC` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_EXIT_PROC(flag: *const u8, proc_param: *mut c_char) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { exit_proc_with_sizes(flag, 1, false, proc_param.cast::<u8>(), 9) }
}

/// Size-aware `CBL_EXIT_PROC` implementation (`0080_system_routine_cbl_exit_proc`).
///
/// # Arguments
///
/// * `flag_ptr` - Pointer to integer operation selector (`0..=3`).
/// * `flag_sz` - Byte size of `flag_ptr`.
/// * `flag_be` - Whether `flag_ptr` is big-endian.
/// * `param_ptr` - Pointer to `8`-byte `PROCEDURE-POINTER` or `9+`-byte `exit-params` record.
/// * `param_sz` - Declared byte size of `param_ptr`.
///
/// # Safety
///
/// Non-null `flag_ptr` and `param_ptr` must reference valid storage of their declared sizes.
#[expect(unsafe_code, reason = "Audited `CBL_EXIT_PROC` registry management.")]
pub unsafe fn exit_proc_with_sizes(
    flag_ptr: *const u8,
    flag_sz: usize,
    flag_be: bool,
    param_ptr: *mut u8,
    param_sz: usize,
) -> i32 {
    if flag_ptr.is_null() || param_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `flag_ptr`.
    let op =
        unsafe { read_signed_int_sized(flag_ptr, if flag_sz == 0 { 1 } else { flag_sz }, flag_be) };
    // SAFETY: First 8 bytes of `param_ptr` hold the procedure pointer address.
    let code_addr = unsafe { core::ptr::read_unaligned(param_ptr.cast::<usize>()) };
    if code_addr == 0 {
        return -1;
    }
    let has_prio_byte = param_sz == 0 || param_sz > size_of::<usize>();
    with_c_abi_state(|st| match op {
        0 => {
            if st.exit_procs.iter().any(|&(a, _)| a == code_addr) {
                return -1;
            }
            st.exit_procs.push((code_addr, 64));
            0
        }
        1 => {
            if let Some(pos) = st.exit_procs.iter().position(|&(a, _)| a == code_addr) {
                let _ignored = st.exit_procs.remove(pos);
                0
            } else {
                -1
            }
        }
        2 => {
            let Some((_, prio)) = st
                .exit_procs
                .iter()
                .copied()
                .find(|&(a, _)| a == code_addr)
                .or_else(|| st.active_exit_proc.filter(|&(a, _)| a == code_addr))
            else {
                return -1;
            };
            if has_prio_byte {
                // SAFETY: Offset `8` inside `9`-byte `exit-params` holds `ppriority`.
                unsafe {
                    *param_ptr.add(size_of::<usize>()) = prio;
                }
            }
            0
        }
        3 => {
            let prio = if has_prio_byte {
                // SAFETY: Offset `8` inside `9`-byte `exit-params` holds `ppriority`.
                unsafe { *param_ptr.add(size_of::<usize>()) }
            } else {
                64
            };
            if let Some(slot) = st.exit_procs.iter_mut().find(|(a, _)| *a == code_addr) {
                slot.1 = prio;
            } else {
                st.exit_procs.push((code_addr, prio));
            }
            0
        }
        _ => -1,
    })
}

/// Registers or removes an unhandled fatal runtime error procedure (`CBL_ERROR_PROC`).
///
/// # Arguments
///
/// * `flag` - Pointer to `1`-byte operation code (`0`=install, `1`=uninstall).
/// * `proc_param` - Pointer to `8`-byte `PROGRAM-POINTER`.
///
/// # Safety
///
/// Non-null `flag` and `proc_param` must reference valid storage.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `CBL_ERROR_PROC` C-ABI symbol."
)]
pub unsafe extern "C" fn CBL_ERROR_PROC(flag: *const u8, proc_param: *const c_char) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { error_proc_with_sizes(flag, 1, false, proc_param.cast::<u8>(), size_of::<usize>()) }
}

/// Size-aware `CBL_ERROR_PROC` implementation (`0081..0082`).
///
/// # Arguments
///
/// * `flag_ptr` - Pointer to integer operation code (`0`=install, `1`=uninstall).
/// * `flag_sz` - Byte size of `flag_ptr`.
/// * `flag_be` - Whether `flag_ptr` is big-endian.
/// * `param_ptr` - Pointer to `8`-byte `PROGRAM-POINTER`.
/// * `param_sz` - Declared byte size of `param_ptr`.
///
/// # Safety
///
/// Non-null `flag_ptr` and `param_ptr` must reference valid storage.
#[must_use]
#[expect(unsafe_code, reason = "Audited `CBL_ERROR_PROC` registry management.")]
pub unsafe fn error_proc_with_sizes(
    flag_ptr: *const u8,
    flag_sz: usize,
    flag_be: bool,
    param_ptr: *const u8,
    param_sz: usize,
) -> i32 {
    _ = param_sz;
    if flag_ptr.is_null() || param_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `flag_ptr`.
    let op =
        unsafe { read_signed_int_sized(flag_ptr, if flag_sz == 0 { 1 } else { flag_sz }, flag_be) };
    // SAFETY: `param_ptr` references an 8-byte `PROGRAM-POINTER` slot.
    let code_addr = unsafe { core::ptr::read_unaligned(param_ptr.cast::<usize>()) };
    if code_addr == 0 {
        return -1;
    }
    with_c_abi_state(|st| match op {
        0 => {
            if !st.error_procs.contains(&code_addr) {
                st.error_procs.push(code_addr);
            }
            0
        }
        1 => {
            if let Some(pos) = st.error_procs.iter().position(|&a| a == code_addr) {
                let _ignored = st.error_procs.remove(pos);
                0
            } else {
                -1
            }
        }
        _ => -1,
    })
}

/// Returns `true` when `name` designates `MicroFocus` / `GnuCOBOL` `X"91"` (`__COBLANG_X91__` or `\u{0091}`).
///
/// # Arguments
///
/// * `name` - Resolved call target identifier.
#[must_use]
pub fn is_x91_target_name(name: &str) -> bool {
    name == "__COBLANG_X91__" || name == "\u{0091}" || name == "\u{FFFD}"
}

/// Resolves an open POSIX file descriptor and its `(open_mode_code, current_offset)` for `target_path`.
///
/// Returns `Some((fd, mode_code, cur_off))` where `mode_code` matches `coblang_rt_file_open`
/// (`0` = `INPUT`, `1` = `OUTPUT`, `2` = `I-O`, `3` = `EXTEND`).
///
/// # Arguments
///
/// * `target_path` - Canonical or resolved filesystem path of the open file.
#[cfg(unix)]
#[must_use]
#[expect(
    unsafe_code,
    reason = "Queries open descriptors via `dup` + `MetadataExt`, zero-byte `write` probe, and `lseek`."
)]
pub(super) fn inspect_open_fd_for_path(target_path: &Path) -> Option<(i32, i32, i64)> {
    use std::os::fd::FromRawFd as _;
    use std::os::unix::fs::MetadataExt as _;

    unsafe extern "C" {
        /// Duplicates an open POSIX file descriptor (`-1` on `EBADF`).
        ///
        /// # Arguments
        ///
        /// * `oldfd` - Candidate descriptor.
        fn dup(oldfd: i32) -> i32;
        /// Zero-byte write probe returning `0` on writable descriptors and `-1` (`EBADF`) on `O_RDONLY`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open POSIX file descriptor.
        /// * `buf` - Valid non-null byte pointer.
        /// * `count` - Zero (`0`).
        fn write(fd: i32, buf: *const core::ffi::c_void, count: usize) -> isize;
        /// Queries current byte offset (`SEEK_CUR` = `1`) on `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open POSIX file descriptor.
        /// * `offset` - Relative byte offset (`0`).
        /// * `whence` - Origin selector (`1` for `SEEK_CUR`).
        fn lseek(fd: i32, offset: isize, whence: i32) -> isize;
    }

    let want_meta = fs::metadata(target_path).ok()?;
    let (want_dev, want_ino) = (want_meta.dev(), want_meta.ino());
    let empty_byte = 0_u8;
    let mut matched_fd: Option<i32> = None;
    let mut any_writable = false;
    let mut max_off = 0_i64;
    for fd in 3..128_i32 {
        // SAFETY: `dup(fd)` safely returns `-1` (`EBADF`) on closed descriptors; owned `dup_fd >= 0` is closed on `File` drop.
        let dup_fd = unsafe { dup(fd) };
        if dup_fd < 0 {
            continue;
        }
        // SAFETY: `dup_fd` is a newly duplicated descriptor owned exclusively by `dup_file`.
        let dup_file = unsafe { fs::File::from_raw_fd(dup_fd) };
        let (fd_dev, fd_ino) = dup_file
            .metadata()
            .map_or((u64::MAX, u64::MAX), |m| (m.dev(), m.ino()));
        drop(dup_file);
        if fd_dev != want_dev || fd_ino != want_ino {
            continue;
        }
        // SAFETY: Zero-byte `write` and `lseek(fd, 0, SEEK_CUR)` never modify file contents or cursor.
        let (wr_rc, off) = unsafe {
            (
                write(fd, (&raw const empty_byte).cast::<core::ffi::c_void>(), 0),
                lseek(fd, 0, 1) as i64,
            )
        };
        if wr_rc >= 0 {
            any_writable = true;
            matched_fd = Some(fd);
            max_off = max_off.max(off.max(0));
        } else if !any_writable {
            matched_fd = Some(fd);
            max_off = max_off.max(off.max(0));
        }
    }
    let fd = matched_fd?;
    let mode_code = if !any_writable {
        0
    } else if max_off > 0 {
        3
    } else {
        1
    };
    Some((fd, mode_code, max_off))
}

#[cfg(not(unix))]
/// Inspects open `FILEIO_STATE` connectors on non-Unix targets (Windows and WebAssembly) to locate
/// the active `LINE SEQUENTIAL` handle, reopen mode, and physical byte offset for `target_path`.
///
/// # Arguments
///
/// * `target_path` - Canonical or resolved filesystem path of the open file.
#[must_use]
pub(super) fn inspect_open_fd_for_path(target_path: &Path) -> Option<(i32, i32, i64)> {
    crate::fileio_abi::inspect_open_x91_connector(target_path)
}

/// Returns `true` when `bytes` begins with a logical line containing an unescaped control byte (`0x01..=0x1F`
/// excluding `\n` and `\r`, not preceded by `0x00`) under `COB_LS_NULLS`.
///
/// # Arguments
///
/// * `bytes` - Remaining file bytes starting at current read offset.
#[must_use]
pub fn has_unescaped_ls_nulls_control_byte(bytes: &[u8]) -> bool {
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'\n' || b == b'\r' {
            return false;
        }
        if b == 0 {
            i += 2;
            continue;
        }
        if b < 0x20 {
            return true;
        }
        i += 1;
    }
    false
}

/// Dispatches `X"91"` system routine functions `46`–`49` (`LS_NULLS` and `LS_INSTAB` switches).
///
/// # Arguments
///
/// * `args` - Raw argument words `[result_ptr, func_ptr, file_bridge_ptr]`.
/// * `sizes` - Declared parameter byte sizes.
/// * `be_flags` - Per-parameter big-endian binary flags.
///
/// # Safety
///
/// Caller guarantees non-null argument pointers reference valid storage.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Audited `X\"91\"` functions `46`..`49` dispatcher."
)]
pub unsafe fn dispatch_x91_builtin(args: &[usize], sizes: &[usize], be_flags: &[u8]) -> i32 {
    let res_ptr = args.first().copied().unwrap_or(0) as *mut u8;
    let fun_ptr = args.get(1).copied().unwrap_or(0) as *const u8;
    let file_ptr = args.get(2).copied().unwrap_or(0) as *const CobX91FileBridge;
    let res_sz = sizes.first().copied().unwrap_or(1).max(1);
    let fun_sz = sizes.get(1).copied().unwrap_or(1).max(1);
    let res_be = be_flags.first().copied().unwrap_or(1) != 0;
    let fun_be = be_flags.get(1).copied().unwrap_or(1) != 0;

    let set_res = |code: u8| {
        if !res_ptr.is_null() {
            // SAFETY: Validated non-null `res_ptr` (`PIC 99 COMP-X`).
            unsafe {
                write_signed_int_sized(res_ptr, res_sz, res_be, i64::from(code));
            }
        }
    };

    if fun_ptr.is_null() {
        set_res(69);
        return 0;
    }
    let fun_code = if fun_sz == 1 {
        // SAFETY: Validated non-null `fun_ptr` (`PIC 99 COMP-X` single byte).
        i32::from(unsafe { *fun_ptr })
    } else {
        // SAFETY: Validated non-null `fun_ptr` (`fun_sz` integer bytes).
        unsafe { read_signed_int_sized(fun_ptr, fun_sz, fun_be) }
    };
    let (env_key, env_val) = match fun_code {
        46 => ("COB_LS_NULLS", "1"),
        47 => ("COB_LS_NULLS", "0"),
        48 => ("COB_LS_INSTAB", "1"),
        49 => ("COB_LS_INSTAB", "0"),
        _ => {
            set_res(69);
            return 0;
        }
    };

    if file_ptr.is_null() {
        set_res(69);
        return 0;
    }
    let sz2 = sizes.get(2).copied().unwrap_or(0);
    let cf_sz = size_of::<crate::cob_types::CobFile>();
    let combined_sz = cf_sz.saturating_add(size_of::<CobX91FileBridge>());
    // SAFETY: Non-null `file_ptr` points to either a `CobFile + CobX91FileBridge` (`sz2 >= combined_sz`)
    // or a standalone 56-byte `CobX91FileBridge` / user buffer (`>= 8` bytes).
    let bridge_opt = unsafe {
        let m0 = core::ptr::read_unaligned(file_ptr.cast::<u64>());
        if m0 == COB_X91_FILE_BRIDGE_MAGIC {
            Some(core::ptr::read_unaligned(file_ptr))
        } else if sz2 >= combined_sz {
            let trailer = file_ptr.byte_add(cf_sz);
            let m_tr = core::ptr::read_unaligned(trailer.cast::<u64>());
            (m_tr == COB_X91_FILE_BRIDGE_MAGIC).then(|| core::ptr::read_unaligned(trailer))
        } else {
            None
        }
    };
    let Some(bridge) = bridge_opt else {
        set_res(69);
        return 0;
    };
    if bridge.is_line_sequential == 0 {
        set_res(69);
        return 0;
    }

    with_global_runtime(|rt| {
        rt.display_staging_mut().clear();
        rt.display_staging_mut().push_raw(env_key.as_bytes());
        rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentName);
        rt.display_staging_mut().push_raw(env_val.as_bytes());
        rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentValue);
    });
    let rec_slice_opt: Option<Vec<u8>> = if sz2 >= combined_sz {
        // SAFETY: `sz2 >= combined_sz` guarantees `file_ptr` begins with a valid 72-byte `CobFile`.
        unsafe {
            let cf = core::ptr::read_unaligned(file_ptr.cast::<crate::cob_types::CobFile>());
            (!cf.record.is_null()).then(|| *cf.record).and_then(|rf| {
                (!rf.data.is_null() && rf.size > 0)
                    .then(|| core::slice::from_raw_parts(rf.data, rf.size).to_vec())
            })
        }
    } else {
        None
    };
    refresh_open_x91_line_seq_file(fun_code, &bridge, rec_slice_opt.as_deref());
    set_res(0);
    0
}

/// Encodes `record` under `COB_LS_INSTAB` while preserving existing `0x09` tab bytes at their raw byte offsets.
///
/// # Arguments
///
/// * `record` - Fixed record slice before trailing-space stripping.
#[must_use]
pub fn encode_instab_preserving_tabs(record: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let end = record.iter().rposition(|&b| b != b' ').map_or(0, |p| p + 1);
    let trimmed = record.get(..end).unwrap_or(&[]);
    let mut exact = Vec::with_capacity(trimmed.len() + 1);
    let mut space_sub = Vec::with_capacity(trimmed.len() + 1);
    for (dst, preserve_tab) in [(&mut exact, true), (&mut space_sub, false)] {
        let mut pending_spaces = 0_usize;
        for (idx, &raw_b) in trimmed.iter().enumerate() {
            if preserve_tab && raw_b == b'\t' {
                dst.resize(dst.len() + pending_spaces, b' ');
                pending_spaces = 0;
                dst.push(b'\t');
                continue;
            }
            let b = if raw_b == b'\t' { b' ' } else { raw_b };
            let col_after = idx + 1;
            if b == b' ' {
                pending_spaces += 1;
                if col_after % 8 == 0 {
                    if pending_spaces >= 2 {
                        dst.push(b'\t');
                    } else {
                        dst.push(b' ');
                    }
                    pending_spaces = 0;
                }
            } else {
                dst.resize(dst.len() + pending_spaces, b' ');
                pending_spaces = 0;
                dst.push(b);
            }
        }
        dst.resize(dst.len() + pending_spaces, b' ');
        dst.push(b'\n');
    }
    (space_sub, exact)
}

/// Synchronizes `PENDING_X91_INSTAB_FIX` before reopening `target_path` in `reopen_mode`.
///
/// # Arguments
///
/// * `target_path` - Resolved filesystem path of the open `LINE SEQUENTIAL` connector.
/// * `reopen_mode` - Reopen mode (`0` = `INPUT`, `1` = `OUTPUT`, `3` = `EXTEND`).
/// * `fun_code` - `X"91"` function code (`46`..=`49`).
/// * `record_preview` - Optional FD record slice captured at `CALL X"91"` time.
pub(super) fn sync_pending_x91_instab_fix(
    target_path: &Path,
    reopen_mode: i32,
    fun_code: i32,
    record_preview: Option<&[u8]>,
) {
    let canon_p = crate::rt_pal::rt_fs_canonicalize_or_normalize(target_path);
    let pending_mtx = PENDING_X91_INSTAB_FIX
        .get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));
    if reopen_mode == 1 {
        let mut guard = pending_mtx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if fun_code == 48
            && let Some(rec_b) = record_preview
            && rec_b.contains(&b'\t')
        {
            let pair = encode_instab_preserving_tabs(rec_b);
            let _ignored = guard.insert(canon_p, pair);
        } else {
            let _ignored = guard.remove(&canon_p);
        }
    } else if reopen_mode == 0 {
        let removed = pending_mtx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&canon_p);
        if let Some((buggy_b, exact_b)) = removed
            && crate::rt_pal::rt_fs_read(&canon_p).ok().as_ref() == Some(&buggy_b)
        {
            let _ignored = crate::rt_pal::rt_fs_write(&canon_p, &exact_b);
        }
    }
}
