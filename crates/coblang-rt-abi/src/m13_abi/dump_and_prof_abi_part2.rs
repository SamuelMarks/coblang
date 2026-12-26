//! Cohesive `dump_and_prof_abi_part2` submodule for `m13_abi`.

use super::dump_and_prof_abi::{handle_m13_prof_flush_all, is_prof_env_enabled};

use super::ec_and_debug_abi::lock_m13;

use super::{RecursiveSaveFrame, SavedMemorySlot};

use crate::read_raw_slice;

use coblang_rt_core::with_global_runtime;

use std::io::Write as _;

/// Expands `COB_PROF_FILE` (`$$`, `$b`, `$f`) and writes the formatted `-fprof` CSV report.
///
/// # Arguments
///
/// * `default_stem` - Fallback module stem if `argv[0]` is unavailable.
/// * `src_file` - Source filename substituted for `$f`.
pub(super) fn flush_prof_csv_report(default_stem: &str, src_file: &str) {
    let arg0_opt = crate::rt_pal::rt_args()
        .into_iter()
        .next()
        .and_then(|a| {
            std::path::Path::new(&a)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_owned)
        })
        .filter(|s| !s.is_empty());
    let arg0_stem = arg0_opt.as_deref().unwrap_or(default_stem);
    let (csv_opt, out_path) = with_global_runtime(|rt| {
        if !is_prof_env_enabled(rt) {
            return (None, String::new());
        }
        let raw_file = rt
            .lookup_env("COB_PROF_FILE")
            .filter(|s| !s.trim().is_empty());
        let path = raw_file.map_or_else(
            || format!("{arg0_stem}.csv"),
            |c| {
                let expanded = c
                    .trim()
                    .replace("$$", "123456")
                    .replace("$b", arg0_stem)
                    .replace("$f", src_file);
                if std::path::Path::new(&expanded)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
                {
                    expanded
                } else {
                    format!("{expanded}.csv")
                }
            },
        );
        let fmt_env = rt.lookup_env("COB_PROF_FORMAT");
        let csv = rt.exceptions().profiler().can_emit_csv().then(|| {
            rt.exceptions()
                .profiler()
                .render_csv_formatted(fmt_env.as_deref(), 123_456)
        });
        if csv.is_some() {
            *rt.exceptions_mut().profiler_mut() =
                coblang_rt_core::exceptions::RuntimeProfiler::new();
        }
        (csv, path)
    });
    if let Some(csv_body) = csv_opt
        && crate::rt_pal::rt_fs_write(std::path::Path::new(&out_path), csv_body.as_bytes()).is_ok()
    {
        let _ignored = writeln!(
            crate::cob_lifecycle_abi::HostStderrWriter,
            "File {out_path} generated"
        );
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    }
}

/// Executes opcodes `0x106` (`READY/RESET TRACE`) and `0x107` (`TRACE_EVENT`).
///
/// # Arguments
///
/// * `op_code` - Trace opcode (`0x106` or `0x107`).
/// * `line_num` - 1-based source line number.
/// * `name_s` - Tab-separated `source_file` and `module_id`.
/// * `cont_s` - Traced section, paragraph, entry, or statement label.
/// * `s1` - Toggle mode (`0x106`) or [`coblang_rt_core::exceptions::TraceItemKind`] code (`0x107`).
pub(super) fn handle_m13_trace_control_op(
    op_code: i32,
    line_num: i32,
    name_s: &str,
    cont_s: &str,
    s1: i64,
) -> i32 {
    use coblang_rt_core::exceptions::TraceItemKind;
    if op_code == 0x106 {
        with_global_runtime(|rt| match s1 {
            1 => rt.exceptions_mut().trace_mut().ready_trace(),
            0 => rt.exceptions_mut().trace_mut().reset_trace(),
            _ => {
                if let Some(v) = rt.lookup_env("COB_SET_TRACE")
                    && matches!(
                        v.trim().to_ascii_uppercase().as_str(),
                        "Y" | "YES" | "1" | "TRUE"
                    )
                {
                    rt.exceptions_mut().trace_mut().ready_trace();
                }
            }
        });
        return 0;
    }
    let (src_file, mod_id) = name_s.split_once('\t').unwrap_or((name_s, cont_s));
    let kind = match s1 {
        0 => TraceItemKind::Entry,
        1 => TraceItemKind::Section,
        2 => TraceItemKind::Paragraph,
        4 => TraceItemKind::Exit,
        _ => TraceItemKind::Statement,
    };
    let line_u = u32::try_from(line_num.max(0)).unwrap_or(0);
    let (formatted_opt, trace_file_opt) = with_global_runtime(|rt| {
        let tf = rt
            .lookup_env("COB_TRACE_FILE")
            .or_else(|| rt.lookup_env("COB_TRACE_FILENAME"));
        let fmt = rt
            .exceptions_mut()
            .trace_mut()
            .format_event(src_file, mod_id, kind, cont_s, line_u);
        (fmt, tf)
    });
    if let Some(text) = formatted_opt {
        if let Some(path) = trace_file_opt.filter(|p| !p.trim().is_empty()) {
            let _ignored =
                crate::rt_pal::rt_fs_append(std::path::Path::new(path.trim()), text.as_bytes());
        } else {
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(text.as_bytes());
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
        }
    }
    0
}

/// Opens a new recursive invocation save frame for a `RECURSIVE` program or `FUNCTION-ID` unit.
#[expect(
    unsafe_code,
    reason = "Audited clean-room recursive frame prologue C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub extern "C" fn coblang_rt_m13_rec_frame_begin() -> i32 {
    let saved_dec_stack = with_global_runtime(|rt| std::mem::take(rt.decimal_stack_mut()));
    lock_m13().recursive_frames.push(RecursiveSaveFrame {
        slots: Vec::new(),
        saved_dec_stack,
    });
    0
}

/// Snapshots `(ptr, len)` into the active recursive save frame so outer `LOCAL-STORAGE`,
/// `LINKAGE` base pointers, and `PERFORM` stacks are restored on recursive return.
///
/// # Arguments
///
/// * `ptr` - Mutable storage global address.
/// * `len` - Byte size of `ptr`.
///
/// # Safety
///
/// When `len > 0` and `!ptr.is_null()`, `ptr` must reference `len` readable/writable static bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room recursive slot snapshot C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m13_rec_frame_save(ptr: *mut u8, len: usize) -> i32 {
    if ptr.is_null() || len == 0 {
        return 0;
    }
    // SAFETY: Validated non-null `ptr` and `len > 0` above; caller passes static storage buffer.
    let snapshot = unsafe { core::slice::from_raw_parts(ptr.cast_const(), len) }.to_vec();
    let slot = SavedMemorySlot {
        addr: ptr.expose_provenance(),
        bytes: snapshot,
    };
    if let Some(frame) = lock_m13().recursive_frames.last_mut() {
        frame.slots.push(slot);
    }
    0
}

/// Pops the active recursive save frame and restores all saved static buffers in reverse order.
///
/// # Safety
///
/// Every address previously passed to [`coblang_rt_m13_rec_frame_save`] in the matching frame
/// must remain a valid static/module global of the recorded length.
#[expect(
    unsafe_code,
    reason = "Audited clean-room recursive frame restore C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m13_rec_frame_restore() -> i32 {
    let popped = lock_m13().recursive_frames.pop();
    let Some(frame) = popped else {
        return 0;
    };
    for slot in frame.slots.into_iter().rev() {
        let ptr = std::ptr::with_exposed_provenance_mut::<u8>(slot.addr);
        // SAFETY: Restores module-global static storage buffer recorded in `coblang_rt_m13_rec_frame_save`.
        let dst = unsafe { core::slice::from_raw_parts_mut(ptr, slot.bytes.len()) };
        dst.copy_from_slice(&slot.bytes);
    }
    with_global_runtime(|rt| *rt.decimal_stack_mut() = frame.saved_dec_stack);
    0
}

/// Writes the accumulated `-fprof` CSV report (`<COB_PROF_FILE>.csv` or `<prog>.csv`) and prints `File ... generated`.
///
/// # Arguments
///
/// * `default_stem_ptr` - UTF-8 default program stem bytes (e.g. `"prog"`).
/// * `default_stem_len` - Byte length of `default_stem_ptr`.
///
/// # Safety
///
/// Non-zero `(default_stem_ptr, default_stem_len)` must reference readable UTF-8 bytes.
#[expect(
    unsafe_code,
    reason = "Audited clean-room `-fprof` CSV flush C-ABI entrypoint."
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn coblang_rt_m13_prof_flush(
    default_stem_ptr: *const u8,
    default_stem_len: usize,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Ok(stem_b) = (unsafe {
        read_raw_slice(
            default_stem_ptr,
            default_stem_len,
            "coblang_rt_m13_prof_flush",
            "stem",
        )
    }) else {
        return -1;
    };
    let stem = String::from_utf8_lossy(stem_b);
    handle_m13_prof_flush_all(&stem, &stem)
}
