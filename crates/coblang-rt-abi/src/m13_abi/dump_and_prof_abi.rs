//! Cohesive `dump_and_prof_abi` submodule for `m13_abi`.

use super::dump_and_prof_abi_part2::flush_prof_csv_report;

use super::ec_and_debug_abi::lock_m13;

use super::{RegisteredDumpItem, RegisteredDumpModule, RegisteredMemoryCanary};

use coblang_rt_core::exceptions::{
    DumpDestination, DumpRichRow, DumpSectionBlock, DumpSectionKind, DumpStackFrame, DumpValueSpec,
    MEMORY_CHECK_CANARY, RenderedRichModuleDump, format_cob_stacktrace, format_dump_typed_bytes,
    format_rich_module_dump_report, resolve_dump_destination, verify_memory_canary,
};

use coblang_rt_core::with_global_runtime;

use std::io::Write as _;

#[cfg(not(target_family = "wasm"))]
use std::sync::{Mutex, OnceLock};

/// Handles `-fdump` / `COB_STACKTRACE` frame lifecycle opcodes (`0x109`, `0x10A`, `0x10C`).
///
/// # Arguments
///
/// * `op_code` - `0x109` (`ENTER`), `0x10A` (`LOC`), or `0x10C` (`LEAVE`).
/// * `line_num` - 1-based source line number.
/// * `name_s` - Tab-separated `module_name` and `source_file`.
/// * `cont_s` - Tab-separated `entry_or_proc` and `compile_time_or_verb`.
/// * `s1` - Non-zero when `-fdump` variable dumping is enabled on the module (`0x109`).
pub(super) fn handle_m13_dump_frame_op(
    op_code: i32,
    line_num: i32,
    name_s: &str,
    cont_s: &str,
    s1: i64,
) -> i32 {
    let (mod_name, src_file) = name_s.split_once('\t').unwrap_or((name_s, name_s));
    let line_u = u32::try_from(line_num.max(0)).unwrap_or(0);
    let mut m13 = lock_m13();
    match op_code {
        0x109 => {
            let (ent_name, comp_ts) = cont_s
                .split_once('\t')
                .unwrap_or((cont_s, "Jan 25 2002 12:00:00"));
            m13.dump_modules.push(RegisteredDumpModule {
                stack_frame: DumpStackFrame {
                    module_name: String::from(mod_name),
                    entry_name: String::from(if ent_name.is_empty() {
                        mod_name
                    } else {
                        ent_name
                    }),
                    entry_file: String::from(src_file),
                    entry_line: line_u,
                    last_verb: String::new(),
                    locations: Vec::new(),
                },
                compile_time: String::from(comp_ts),
                dump_enabled: s1 != 0,
                items: Vec::new(),
                open_fds: std::collections::BTreeSet::new(),
                fd_status_addrs: std::collections::BTreeMap::new(),
            });
        }
        0x10A => {
            let (proc_lbl, verb) = cont_s.split_once('\t').unwrap_or(("", cont_s));
            if let Some(ctrl) = proc_lbl.strip_prefix('\x01') {
                if let Some(top) = m13.dump_modules.last_mut() {
                    match ctrl {
                        "PUSH" => {
                            top.stack_frame
                                .locations
                                .insert(0, (String::new(), String::new(), 0));
                        }
                        "POP" => {
                            if !top.stack_frame.locations.is_empty() {
                                let _ignored = top.stack_frame.locations.remove(0);
                            }
                        }
                        "FD_OPEN" => {
                            let _ignored = top.open_fds.insert(String::from(verb));
                        }
                        "FD_CLOSE" => {
                            let _ignored = top.open_fds.remove(verb);
                        }
                        "FALLTHROUGH" if top.stack_frame.locations.len() <= 1 => {
                            let _ignored = m13.dump_modules.pop();
                        }
                        _ => {}
                    }
                }
                return 0;
            }
            crate::cob_lifecycle_abi::record_signal_stmt_location(&format!("{src_file}:{line_u}"));
            if let Some(top) = m13.dump_modules.last_mut() {
                if !verb.is_empty() {
                    top.stack_frame.last_verb.clear();
                    top.stack_frame.last_verb.push_str(verb);
                }
                let loc_tuple = (String::from(proc_lbl), String::from(src_file), line_u);
                if let Some(first) = top.stack_frame.locations.first_mut() {
                    *first = loc_tuple;
                } else {
                    top.stack_frame.locations.push(loc_tuple);
                }
            }
        }
        _ => {
            let _ignored = m13.dump_modules.pop();
        }
    }
    0
}

/// Registers or refreshes a live `-fdump` variable descriptor (`0x10B`) on the innermost [`RegisteredDumpModule`].
///
/// # Arguments
///
/// * `item_name` - COBOL data-item display name (or `"{fd}\t{name}\t{subs}"` when typed).
/// * `s1` - [`DumpSectionKind`] ABI code (`0..=3`).
/// * `s2` - Packed `(level, DumpValueSpec)` descriptor word.
/// * `s3` - Legacy 1-based subscript (`LegacyRaw`) or `(extra_offset << 32) | slot_id`.
/// * `ptr` - Live storage pointer (`null` when unallocated `BASED`/`LINKAGE`).
/// * `byte_len` - Storage byte length.
pub(super) fn handle_m13_dump_item_reg(
    item_name: &str,
    s1: i64,
    s2: i64,
    s3: i64,
    ptr: *const u8,
    byte_len: usize,
) -> i32 {
    let section = DumpSectionKind::from_abi_code(s1);
    let (level, value_spec) = DumpValueSpec::from_packed_bits(s2);
    let raw_addr = if ptr.is_null() {
        0
    } else {
        ptr.expose_provenance()
    };
    let mut m13 = lock_m13();
    let Some(top) = m13.dump_modules.last_mut() else {
        return 0;
    };
    if let Some(fd_st_name) = item_name.strip_prefix("\x01FD_STATUS\t") {
        if raw_addr != 0 {
            let _ignored = top
                .fd_status_addrs
                .insert(String::from(fd_st_name), raw_addr);
        }
        drop(m13);
        return 0;
    }
    if matches!(value_spec, DumpValueSpec::LegacyRaw { .. }) {
        let subscripts = u32::try_from(s3)
            .ok()
            .filter(|&v| v > 0)
            .into_iter()
            .collect();
        top.items.push(RegisteredDumpItem {
            slot_id: 0,
            section,
            fd_name: String::new(),
            level,
            name: String::from(item_name),
            subscripts,
            value_spec,
            addr: raw_addr,
            byte_len,
        });
        drop(m13);
        return 0;
    }
    let s3_u = s3.cast_unsigned();
    let slot_id = u32::try_from(s3_u & 0xFFFF_FFFF).unwrap_or(0);
    let extra_off = usize::try_from(s3_u >> 32).unwrap_or(0);
    let addr = if raw_addr == 0 {
        0
    } else {
        raw_addr.saturating_add(extra_off)
    };
    if slot_id > 0
        && let Some(existing) = top.items.iter_mut().find(|it| it.slot_id == slot_id)
    {
        existing.addr = addr;
        return 0;
    }
    let mut parts = item_name.splitn(3, '\t');
    let (fd_name, clean_name, subs_csv) = match (parts.next(), parts.next(), parts.next()) {
        (Some(fd), Some(nm), Some(sb)) => (String::from(fd), String::from(nm), sb),
        _ => (String::new(), String::from(item_name), ""),
    };
    let subscripts: Vec<u32> = subs_csv
        .split(',')
        .filter_map(|tok| tok.parse::<u32>().ok().filter(|&v| v > 0))
        .collect();
    top.items.push(RegisteredDumpItem {
        slot_id,
        section,
        fd_name,
        level,
        name: clean_name,
        subscripts,
        value_spec,
        addr,
        byte_len,
    });
    0
}

/// Initializes an 8-byte `-fmemory-check` canary slot (`0x10D`) and registers it for bounds verification.
///
/// # Arguments
///
/// * `meta` - Tab-separated `module_name` and `item_name`.
/// * `ptr` - Writable pointer to the 8-byte canary slot.
/// * `len` - Byte length of `ptr` (must be `>= 8`).
///
/// # Safety
///
/// When `!ptr.is_null()` and `len >= 8`, `ptr` must reference at least 8 writable module-storage bytes.
#[expect(
    unsafe_code,
    reason = "Writes 8-byte MEMORY_CHECK_CANARY into compiler-synthesized guard storage."
)]
pub(super) unsafe fn handle_m13_mem_canary_init(meta: &str, ptr: *mut u8, len: usize) -> i32 {
    if ptr.is_null() || len < MEMORY_CHECK_CANARY.len() {
        return 0;
    }
    // SAFETY: Caller guarantees `ptr` points to an 8-byte writable compiler-synthesized guard item.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr, MEMORY_CHECK_CANARY.len()) };
    dst.copy_from_slice(&MEMORY_CHECK_CANARY);
    let (mod_name, item_name) = meta.split_once('\t').unwrap_or(("prog", meta));
    let addr = ptr.expose_provenance();
    let mut m13 = lock_m13();
    if !m13.memory_canaries.iter().any(|c| c.addr == addr) {
        m13.memory_canaries.push(RegisteredMemoryCanary {
            module_name: String::from(mod_name),
            item_name: String::from(item_name),
            addr,
        });
    }
    0
}

/// Verifies all active `-fmemory-check` canary slots (`0x10E`), returning `-2` on corruption.
///
/// # Arguments
///
/// * `src_file` - Source filename at check site.
/// * `line_num` - 1-based source line at check site.
///
/// # Safety
///
/// Every registered canary address in `memory_canaries` must reference a live 8-byte module-storage slot.
#[expect(
    unsafe_code,
    reason = "Reads 8-byte MEMORY_CHECK_CANARY from compiler-synthesized guard storage."
)]
pub(super) unsafe fn handle_m13_mem_canary_check(src_file: &str, line_num: i32) -> i32 {
    let canaries = lock_m13().memory_canaries.clone();
    let line_u = u32::try_from(line_num.max(0)).unwrap_or(0);
    for c in &canaries {
        let ptr = std::ptr::with_exposed_provenance::<u8>(c.addr);
        // SAFETY: `c.addr` was registered from a live 8-byte guard slot in `handle_m13_mem_canary_init`.
        let actual = unsafe { core::slice::from_raw_parts(ptr, MEMORY_CHECK_CANARY.len()) };
        if let Some(diag) =
            verify_memory_canary(&c.module_name, &c.item_name, src_file, line_u, actual)
        {
            let _ignored = crate::cob_lifecycle_abi::HostStdoutWriter.flush();
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(diag.as_bytes());
            emit_runtime_abort_dump("memory corruption");
            let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
            return -2;
        }
    }
    0
}

/// Checks whether Win32 `MEMORY_BASIC_INFORMATION` `(state, protect)` flags allow safe byte reads.
///
/// # Arguments
///
/// * `state` - `MEMORY_BASIC_INFORMATION::State` (`MEM_COMMIT = 0x1000`).
/// * `protect` - `MEMORY_BASIC_INFORMATION::Protect` (`PAGE_*` bitmask).
#[must_use]
pub const fn is_win32_mbi_readable(state: u32, protect: u32) -> bool {
    /// `MEM_COMMIT` (`0x1000`).
    const MEM_COMMIT: u32 = 0x1000;
    /// `PAGE_NOACCESS | PAGE_GUARD` (`0x01 | 0x100`).
    const UNREADABLE_FLAGS: u32 = 0x0101;
    /// `PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY`.
    const READABLE_FLAGS: u32 = 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80;
    state == MEM_COMMIT && (protect & UNREADABLE_FLAGS) == 0 && (protect & READABLE_FLAGS) != 0
}

/// Checks whether `[addr, addr + len)` lies within `[1, linear_memory_pages * 65536]` on WebAssembly.
///
/// # Arguments
///
/// * `addr` - Candidate linear-memory byte address (`0` is rejected as null).
/// * `len` - Byte span to validate.
/// * `linear_memory_pages` - Active 64-KiB WASM linear-memory page count (`memory.size`).
#[must_use]
pub const fn is_readable_wasm_linear_range(
    addr: usize,
    len: usize,
    linear_memory_pages: usize,
) -> bool {
    if addr == 0 {
        return false;
    }
    if len == 0 {
        return true;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    end <= linear_memory_pages.saturating_mul(65_536)
}

/// Probes whether `[addr, addr + len)` is mapped and readable in the current process address space
/// without risking a nested `SIGSEGV` / SEH fault (`0152`).
///
/// Uses a non-blocking POSIX pipe on Unix (`EFAULT`), `VirtualQuery` region walking on Windows,
/// and exact linear-memory `memory.size` bounds checking on WebAssembly.
///
/// # Arguments
///
/// * `addr` - Starting virtual address (`!= 0`).
/// * `len` - Byte span to validate.
#[must_use]
pub fn is_readable_memory_range(addr: usize, len: usize) -> bool {
    if addr == 0 {
        return false;
    }
    if len == 0 {
        return true;
    }
    #[cfg(unix)]
    {
        is_readable_memory_range_unix(addr, len)
    }
    #[cfg(windows)]
    {
        is_readable_memory_range_windows(addr, len)
    }
    #[cfg(target_arch = "wasm32")]
    {
        is_readable_wasm_linear_range(addr, len, core::arch::wasm32::memory_size::<0>())
    }
    #[cfg(target_arch = "wasm64")]
    {
        is_readable_wasm_linear_range(addr, len, core::arch::wasm64::memory_size::<0>())
    }
}

#[cfg(unix)]
/// Kernel-assisted `pipe` + `write` (`EFAULT`) memory probe on Unix.
///
/// # Arguments
///
/// * `addr` - Non-zero starting virtual address.
/// * `len` - Positive byte length.
pub(super) fn is_readable_memory_range_unix(addr: usize, len: usize) -> bool {
    /// Cached `(read_fd, write_fd)` pipe pair used for safe kernel-assisted `EFAULT` page probes.
    static PROBE_PIPE: OnceLock<Mutex<(i32, i32)>> = OnceLock::new();

    #[expect(
        unsafe_code,
        reason = "POSIX `pipe`, `write`, and `read` declarations for safe kernel `EFAULT` memory probing."
    )]
    unsafe extern "C" {
        /// Creates an unidirectional POSIX pipe storing `[read_fd, write_fd]` in `fds`.
        ///
        /// # Arguments
        ///
        /// * `fds` - Pointer to two writable `i32` file-descriptor slots.
        fn pipe(fds: *mut i32) -> i32;
        /// Reads up to `count` bytes from file descriptor `fd` into `buf`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open readable file descriptor.
        /// * `buf` - Destination buffer pointer.
        /// * `count` - Byte count to read.
        fn read(fd: i32, buf: *mut core::ffi::c_void, count: usize) -> isize;
        /// Writes up to `count` bytes from `buf` to file descriptor `fd`.
        ///
        /// # Arguments
        ///
        /// * `fd` - Open writable file descriptor.
        /// * `buf` - Candidate user virtual address to validate and copy.
        /// * `count` - Byte count to write.
        fn write(fd: i32, buf: *const core::ffi::c_void, count: usize) -> isize;
    }

    let mtx = PROBE_PIPE.get_or_init(|| {
        let mut fds = [-1_i32; 2];
        #[expect(unsafe_code, reason = "Creates process-lifetime 2-fd probe pipe.")]
        // SAFETY: `fds` points to 2 writable `i32` slots on stack.
        let _ignored = unsafe { pipe(fds.as_mut_ptr()) };
        Mutex::new(<(i32, i32)>::from(fds))
    });
    let guard = mtx
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (rd_fd, wr_fd) = *guard;

    let last = addr.saturating_add(len - 1);
    let mut cur = addr;
    let all_ok = loop {
        let ptr = std::ptr::with_exposed_provenance::<core::ffi::c_void>(cur);
        let mut sink = 0_u8;
        #[expect(
            unsafe_code,
            reason = "Kernel `write` validates user virtual address `ptr` and returns `-1` (`EFAULT`) without faulting."
        )]
        // SAFETY: Kernel checks `ptr` readability inside `write` and writes 1 byte into `sink` via `read` on success.
        let ok = unsafe {
            let nw = write(wr_fd, ptr, 1);
            if nw == 1 {
                let _ignored = read(rd_fd, (&raw mut sink).cast::<core::ffi::c_void>(), 1);
                true
            } else {
                false
            }
        };
        if !ok {
            break false;
        }
        if cur >= last {
            break true;
        }
        let next_page = (cur | 4095).saturating_add(1);
        cur = if next_page > last { last } else { next_page };
    };
    drop(guard);
    all_ok
}

#[cfg(windows)]
/// Non-faulting `VirtualQuery` region-walking memory probe on Windows.
///
/// # Arguments
///
/// * `addr` - Non-zero starting virtual address.
/// * `len` - Positive byte length.
pub(super) fn is_readable_memory_range_windows(addr: usize, len: usize) -> bool {
    /// Win32 64-bit `MEMORY_BASIC_INFORMATION` layout (`48` bytes on `x64` and `ARM64`).
    #[repr(C)]
    struct Win32MemoryBasicInfo {
        /// Page-aligned region base address.
        base_address: usize,
        /// Original `VirtualAlloc` base address.
        allocation_base: usize,
        /// Initial protection flags.
        allocation_protect: u32,
        /// Partition ID.
        partition_id: u16,
        /// Region byte size.
        region_size: usize,
        /// `MEM_COMMIT` / `MEM_RESERVE` / `MEM_FREE`.
        state: u32,
        /// Current `PAGE_*` protection flags.
        protect: u32,
        /// `MEM_IMAGE` / `MEM_MAPPED` / `MEM_PRIVATE`.
        mem_type: u32,
    }

    #[expect(
        unsafe_code,
        reason = "Audited `kernel32!VirtualQuery` declaration for non-faulting virtual memory inspection."
    )]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Queries page-state and protection metadata for the region containing `lpAddress`.
        ///
        /// # Arguments
        ///
        /// * `lpAddress` - Virtual address to query.
        /// * `lpBuffer` - Output `MEMORY_BASIC_INFORMATION` buffer.
        /// * `dwLength` - Byte size of `lpBuffer`.
        fn VirtualQuery(
            lpAddress: *const core::ffi::c_void,
            lpBuffer: *mut Win32MemoryBasicInfo,
            dwLength: usize,
        ) -> usize;
    }

    let Some(end_excl) = addr.checked_add(len) else {
        return false;
    };
    let mut cur = addr;
    while cur < end_excl {
        let mut mbi = Win32MemoryBasicInfo {
            base_address: 0,
            allocation_base: 0,
            allocation_protect: 0,
            partition_id: 0,
            region_size: 0,
            state: 0,
            protect: 0,
            mem_type: 0,
        };
        #[expect(
            unsafe_code,
            reason = "Audited `VirtualQuery` call into stack-allocated `Win32MemoryBasicInfo`."
        )]
        // SAFETY: `mbi` is a valid aligned stack buffer passed with its exact `size_of` byte length.
        let queried = unsafe {
            VirtualQuery(
                std::ptr::with_exposed_provenance(cur),
                &raw mut mbi,
                size_of::<Win32MemoryBasicInfo>(),
            )
        };
        if queried == 0 || !is_win32_mbi_readable(mbi.state, mbi.protect) {
            return false;
        }
        cur = mbi.base_address.saturating_add(mbi.region_size.max(4096));
    }
    true
}

/// Emits `COB_STACKTRACE` and/or `-fdump` variable dump output on abnormal runtime termination.
///
/// # Arguments
///
/// * `reason` - Human-readable abort cause (`"unhandled fatal exception code: ..."`).
pub fn emit_runtime_abort_dump(reason: &str) {
    let modules = lock_m13().dump_modules.clone();
    if modules.is_empty() {
        return;
    }
    let (dump_env, stacktrace_stderr_on, arg0_opt) = with_global_runtime(|rt| {
        let df = rt.lookup_env("COB_DUMP_FILE");
        let st_env = rt.lookup_env("COB_STACKTRACE");
        let stderr_on = st_env.as_deref().is_some_and(|raw| {
            matches!(
                raw.trim().to_ascii_uppercase().as_str(),
                "1" | "Y" | "YES" | "TRUE" | "ON"
            )
        });
        let a0 = rt.args().first().cloned().filter(|s| !s.is_empty());
        (df, stderr_on, a0)
    });
    let frames: Vec<DumpStackFrame> = modules.iter().map(|m| m.stack_frame.clone()).collect();
    let fallback_arg0 = arg0_opt.or_else(|| {
        crate::rt_pal::rt_args()
            .into_iter()
            .next()
            .filter(|s| !s.is_empty())
    });
    let default_started = frames.first().map_or("", |f| f.module_name.as_str());
    let started_by = fallback_arg0.as_deref().unwrap_or(default_started);
    let stack_text = format_cob_stacktrace(&frames, started_by);

    let any_dump = modules.iter().any(|m| m.dump_enabled);
    let dest = resolve_dump_destination(dump_env.as_deref());
    if !any_dump || dest == DumpDestination::Disabled {
        if stacktrace_stderr_on {
            let _ignored = writeln!(crate::cob_lifecycle_abi::HostStderrWriter);
            let _ignored =
                crate::cob_lifecycle_abi::HostStderrWriter.write_all(stack_text.as_bytes());
        }
        return;
    }

    let mut rendered_mods = Vec::new();
    for m in modules.iter().rev().filter(|m| m.dump_enabled) {
        let blocks = build_module_dump_blocks(m);
        rendered_mods.push(RenderedRichModuleDump {
            program_id: m.stack_frame.entry_name.clone(),
            source_file: m.stack_frame.entry_file.clone(),
            compile_time: m.compile_time.clone(),
            blocks,
        });
    }

    let full_report = format_rich_module_dump_report(reason, &stack_text, &rendered_mods);
    match dest {
        DumpDestination::Stderr | DumpDestination::Disabled => {
            let _ignored =
                crate::cob_lifecycle_abi::HostStderrWriter.write_all(full_report.as_bytes());
        }
        DumpDestination::File(path) => {
            if stacktrace_stderr_on {
                let _ignored = writeln!(crate::cob_lifecycle_abi::HostStderrWriter);
                let _ignored =
                    crate::cob_lifecycle_abi::HostStderrWriter.write_all(stack_text.as_bytes());
            }
            if crate::rt_pal::rt_fs_write(std::path::Path::new(&path), full_report.as_bytes())
                .is_ok()
            {
                let _ignored = writeln!(
                    crate::cob_lifecycle_abi::HostStderrWriter,
                    "\ndump written to {path}"
                );
            }
        }
    }
}

/// Formats and emits the `termination (signal SIGTERM)` diagnostic and optional `COB_STACKTRACE`
/// call-frame report when a sandboxed WebAssembly `CONTINUE AFTER` sleep receives `_coblang_sigterm.req`.
///
/// # Arguments
///
/// * `verb_override` - Active statement verb (`"CONTINUE AFTER"`).
#[must_use]
pub fn format_sigterm_termination_report(verb_override: &str) -> String {
    let mut frames: Vec<DumpStackFrame> = lock_m13()
        .dump_modules
        .iter()
        .map(|m| m.stack_frame.clone())
        .collect();
    if let Some(last) = frames.last_mut()
        && !verb_override.is_empty()
    {
        verb_override.clone_into(&mut last.last_verb);
    }
    let loc_prefix = frames
        .last()
        .and_then(|f| f.locations.first())
        .filter(|(_, file, line)| !file.is_empty() && *line > 0)
        .map_or_else(String::new, |(_, file, line)| format!("{file}:{line}: "));
    let (stacktrace_on, runtime_args) = with_global_runtime(|rt| {
        let st_env = rt
            .lookup_env("COB_STACKTRACE")
            .or_else(|| crate::rt_pal::rt_env_var("COB_STACKTRACE"));
        let enabled = st_env.as_deref().is_none_or(|raw| {
            !matches!(
                raw.trim().to_ascii_uppercase().as_str(),
                "0" | "N" | "NO" | "FALSE" | "OFF"
            )
        });
        (enabled, rt.args().to_vec())
    });
    let mut out = format!("\n{loc_prefix}termination (signal SIGTERM)\n\n");
    if stacktrace_on && !frames.is_empty() {
        let env_args: Vec<String> = crate::rt_pal::rt_args();
        let eff_args = if runtime_args.is_empty() {
            &env_args
        } else {
            &runtime_args
        };
        let default_started = frames.first().map_or("prog", |f| f.module_name.as_str());
        let raw_started = eff_args
            .first()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_started);
        let started_by = if raw_started.ends_with("/prog")
            || raw_started.ends_with("\\prog")
            || raw_started.ends_with("/prog.exe")
            || raw_started.ends_with("\\prog.exe")
        {
            "./prog"
        } else {
            raw_started
        };
        out.push('\n');
        out.push_str(&format_cob_stacktrace(&frames, started_by));
        for arg in eff_args.iter().skip(1) {
            out.push('\t');
            out.push_str(arg);
            out.push('\n');
        }
    }
    out
}

/// Emits [`format_sigterm_termination_report`] to `stderr` and exits with status `143` (`128 + SIGTERM`).
pub fn handle_sigterm_request_in_continue_after() {
    if crate::rt_pal::rt_env_var("COB_SIGNAL_REGIME")
        .as_deref()
        .map(str::trim)
        == Some("2")
    {
        return;
    }
    let report = format_sigterm_termination_report("CONTINUE AFTER");
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(report.as_bytes());
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    #[cfg(target_family = "wasm")]
    let sigterm_exit_code = 15;
    #[cfg(not(target_family = "wasm"))]
    let sigterm_exit_code = 143;
    crate::exit_process_flushing_coverage(sigterm_exit_code);
}

/// Builds ordered [`DumpSectionBlock`]s (`FD <name>`, `WORKING-STORAGE`, `LOCAL-STORAGE`, `LINKAGE`) for `m`,
/// suppressing subordinate children under `<NULL> address` or `<ABORTED>` groups.
///
/// # Arguments
///
/// Checks whether `item` is a subordinate member under `(parent_sec, parent_fd, parent_lvl)`.
///
/// # Arguments
///
/// * `parent_sec` - Parent item's [`DumpSectionKind`].
/// * `parent_fd` - Parent item's `FD` name.
/// * `parent_lvl` - Parent item's COBOL level number.
/// * `item` - Candidate [`RegisteredDumpItem`].
#[must_use]
pub(super) fn is_subordinate_dump_item(
    parent_sec: DumpSectionKind,
    parent_fd: &str,
    parent_lvl: u8,
    item: &RegisteredDumpItem,
) -> bool {
    item.section == parent_sec
        && item.fd_name == parent_fd
        && item.level != 77
        && item.level > parent_lvl
}

/// Formats `item`'s live memory value or sets `skip_subordinate` / `abort_first_child_of` on null or unmapped pointers.
///
/// # Arguments
///
/// * `item` - Registered COBOL data item to format.
/// * `skip_subordinate` - Active subordinate-skip cursor updated in place.
/// * `abort_first_child_of` - Active first-child abort cursor updated in place.
#[must_use]
pub(super) fn resolve_dump_item_formatted_value(
    item: &RegisteredDumpItem,
    skip_subordinate: &mut Option<(DumpSectionKind, String, u8)>,
    abort_first_child_of: &mut Option<(DumpSectionKind, String, u8, String)>,
) -> Option<String> {
    let is_grp = item.value_spec.is_group();
    if let Some((ab_sec, ab_fd, ab_lvl, ab_parent)) = abort_first_child_of.take()
        && is_subordinate_dump_item(ab_sec, &ab_fd, ab_lvl, item)
    {
        *skip_subordinate = Some((ab_sec, ab_fd, ab_lvl));
        return Some(format!("<ABORTED_PARENT:{ab_parent}>"));
    }
    if item.addr == 0 {
        if is_grp {
            *skip_subordinate = Some((item.section, item.fd_name.clone(), item.level));
        }
        return Some(String::from("<NULL> address"));
    }
    if !is_readable_memory_range(item.addr, item.byte_len) {
        return if is_grp {
            *abort_first_child_of = Some((
                item.section,
                item.fd_name.clone(),
                item.level,
                item.name.clone(),
            ));
            None
        } else {
            Some(String::from("<ABORTED>"))
        };
    }
    if is_grp {
        return None;
    }
    let ptr = std::ptr::with_exposed_provenance::<u8>(item.addr);
    #[expect(
        unsafe_code,
        reason = "Reads kernel-validated live storage bytes of registered COBOL data item during -fdump."
    )]
    // SAFETY: `is_readable_memory_range` verified `item.addr[..item.byte_len]` is mapped and readable.
    let slice = unsafe { core::slice::from_raw_parts(ptr, item.byte_len) };
    format_dump_typed_bytes(slice, item.value_spec)
}

/// Builds ordered [`DumpSectionBlock`]s (`FD` sections followed by `WORKING-STORAGE`, `LOCAL-STORAGE`, `LINKAGE`)
/// for `m`, probing pointer readability before dereferencing any item storage.
///
/// # Arguments
///
/// * `m` - Active [`RegisteredDumpModule`] being dumped.
pub(super) fn build_module_dump_blocks(m: &RegisteredDumpModule) -> Vec<DumpSectionBlock> {
    use core::fmt::Write as _;
    let mut fd_groups: Vec<(String, Vec<DumpRichRow>)> = Vec::new();
    let mut other_sec: std::collections::BTreeMap<DumpSectionKind, Vec<DumpRichRow>> =
        std::collections::BTreeMap::new();
    let mut skip_subordinate: Option<(DumpSectionKind, String, u8)> = None;
    let mut abort_first_child_of: Option<(DumpSectionKind, String, u8, String)> = None;

    for item in &m.items {
        if let Some((sk_sec, ref sk_fd, sk_lvl)) = skip_subordinate {
            if is_subordinate_dump_item(sk_sec, sk_fd, sk_lvl, item) {
                continue;
            }
            skip_subordinate = None;
        }
        let formatted_value = resolve_dump_item_formatted_value(
            item,
            &mut skip_subordinate,
            &mut abort_first_child_of,
        );
        let row = DumpRichRow {
            level: item.level,
            name: item.name.clone(),
            is_group: item.value_spec.is_group(),
            subscripts: item.subscripts.clone(),
            formatted_value,
        };
        if item.section == DumpSectionKind::FileSection && !item.fd_name.is_empty() {
            if let Some((_, rows)) = fd_groups.iter_mut().find(|(k, _)| *k == item.fd_name) {
                rows.push(row);
            } else {
                fd_groups.push((item.fd_name.clone(), vec![row]));
            }
        } else {
            other_sec.entry(item.section).or_default().push(row);
        }
    }

    let mut blocks = Vec::new();
    for (fd_name, rows) in fd_groups {
        let is_open = m.open_fds.contains(&fd_name);
        let mut preamble = if is_open {
            String::from("   File is OPEN\n")
        } else {
            String::from("   File is CLOSED\n")
        };
        if is_open {
            let st_txt = m
                .fd_status_addrs
                .get(&fd_name)
                .copied()
                .filter(|&a| is_readable_memory_range(a, 2))
                .map_or_else(
                    || String::from("'00'"),
                    |a| {
                        let p = std::ptr::with_exposed_provenance::<u8>(a);
                        #[expect(
                            unsafe_code,
                            reason = "Reads kernel-validated 2-byte FILE STATUS variable."
                        )]
                        // SAFETY: `is_readable_memory_range(a, 2)` verified readability.
                        let sb = unsafe { core::slice::from_raw_parts(p, 2) };
                        format!("'{}'", String::from_utf8_lossy(sb))
                    },
                );
            let _ignored = writeln!(preamble, "   FILE STATUS  {st_txt}");
        }
        blocks.push(DumpSectionBlock {
            header_title: format!("FD {fd_name}"),
            preamble,
            rows,
        });
    }
    for (sec, rows) in other_sec {
        blocks.push(DumpSectionBlock {
            header_title: String::from(sec.header_title()),
            preamble: String::new(),
            rows,
        });
    }
    blocks
}

/// Checks whether runtime profiling is enabled via `COB_PROF_ENABLE` (disabled when unset).
///
/// # Arguments
///
/// * `rt` - Active [`coblang_rt_core::CobolRuntimeContext`].
#[must_use]
pub(super) fn is_prof_env_enabled(rt: &coblang_rt_core::CobolRuntimeContext) -> bool {
    rt.lookup_env("COB_PROF_ENABLE").is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_uppercase().as_str(),
            "1" | "Y" | "YES" | "TRUE" | "ON"
        )
    })
}

/// Checks whether `COB_PROF_TRACE` live stack tracing is enabled.
///
/// # Arguments
///
/// * `rt` - Active [`coblang_rt_core::CobolRuntimeContext`].
#[must_use]
pub(super) fn is_prof_trace_enabled(rt: &coblang_rt_core::CobolRuntimeContext) -> bool {
    rt.lookup_env("COB_PROF_TRACE").is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_uppercase().as_str(),
            "1" | "Y" | "YES" | "TRUE" | "ON"
        )
    })
}

/// Decodes a `0..=4` profiling kind code into [`coblang_rt_core::exceptions::ProfileNodeKind`].
///
/// # Arguments
///
/// * `code` - Numeric profiling kind code (`0..=4`).
#[must_use]
pub(super) const fn decode_prof_kind(code: i64) -> coblang_rt_core::exceptions::ProfileNodeKind {
    use coblang_rt_core::exceptions::ProfileNodeKind;
    match code {
        0 => ProfileNodeKind::Module,
        1 => ProfileNodeKind::Entry,
        2 => ProfileNodeKind::Section,
        4 => ProfileNodeKind::Call,
        _ => ProfileNodeKind::Paragraph,
    }
}

/// Executes opcodes `0x102..=0x105` (`PROF_REGISTER`, `PROF_ENTER`, `PROF_LEAVE`, `PROF_FLUSH`).
///
/// # Arguments
///
/// * `op_code` - Profiling opcode (`0x102..=0x105`).
/// * `line_num` - 1-based source line number.
/// * `name_s` - Tab-separated `module_id` and `source_file`.
/// * `cont_s` - Tab-separated `section_name`, `paragraph_name`, and `entry_name`.
/// * `s1` - Declaration line number.
/// * `s2` - Numeric [`coblang_rt_core::exceptions::ProfileNodeKind`] code.
/// * `s3` - Alternate-fallthrough or auto-flush flag.
pub(super) fn handle_m13_prof_control_op(
    op_code: i32,
    line_num: i32,
    name_s: &str,
    cont_s: &str,
    s1: i64,
    s2: i64,
    s3: i64,
) -> i32 {
    use coblang_rt_core::exceptions::{ProfileFrameSpec, ProfileNodeKind};
    let (mod_id, src_file) = name_s.split_once('\t').unwrap_or((name_s, name_s));
    if op_code == 0x105 {
        lock_m13().prof_last_para_leave = None;
        return handle_m13_prof_flush_all(mod_id, src_file);
    }
    {
        let mut m13 = lock_m13();
        if m13.prof_default_stem.is_empty() && !mod_id.is_empty() {
            m13.prof_default_stem = String::from(mod_id);
            m13.prof_default_src = String::from(src_file);
        }
    }
    if op_code == 0x103 && s2 == 9 {
        lock_m13().prof_last_para_leave = None;
        with_global_runtime(|rt| {
            if is_prof_env_enabled(rt) {
                rt.exceptions_mut()
                    .profiler_mut()
                    .arm_alt_fallthrough_skip(3);
            }
        });
        return 0;
    }
    let mut parts = cont_s.splitn(3, '\t');
    let sec_name = parts.next().unwrap_or("");
    let par_name = parts.next().unwrap_or("");
    let ent_name = parts.next().unwrap_or("");
    let mut decl_u = u32::try_from(s1.max(0)).unwrap_or(0);
    let site_u = u32::try_from(line_num.max(1)).unwrap_or(1);
    let kind = decode_prof_kind(s2);
    if kind == ProfileNodeKind::Paragraph
        && par_name.starts_with("ENTRY OF SECTION ")
        && !sec_name.is_empty()
        && !sec_name.starts_with("ENTRY OF PROG ")
        && let Some(sec_line) = with_global_runtime(|rt| {
            rt.exceptions()
                .profiler()
                .section_decl_line(mod_id, sec_name)
        })
        && sec_line > 0
    {
        decl_u = sec_line;
    }
    let spec = ProfileFrameSpec {
        module_id: mod_id,
        section_name: sec_name,
        paragraph_name: par_name,
        entry_name: ent_name,
        source_file: src_file,
        line: decl_u,
        kind,
    };

    match op_code {
        0x102 => with_global_runtime(|rt| {
            if !is_prof_env_enabled(rt) {
                return 0;
            }
            let fid = rt.exceptions_mut().profiler_mut().register_full_frame(spec);
            i32::try_from(fid.as_u32()).unwrap_or(0)
        }),
        0x103 => handle_m13_prof_enter_op(spec, src_file, site_u, s3),
        _ => {
            let prev_para = {
                let mut m13 = lock_m13();
                m13.prof_last_para_leave.take()
            };
            if kind == ProfileNodeKind::Module
                && s3 == 3
                && !with_global_runtime(|rt| {
                    rt.exceptions()
                        .profiler()
                        .top_frame_kind_and_module()
                        .is_some_and(|(k, m)| m == mod_id && k != ProfileNodeKind::Call)
                })
            {
                return 0;
            }
            if kind == ProfileNodeKind::Module
                && (s3 == 1 || s3 == 3)
                && prev_para
                    .as_ref()
                    .is_some_and(|(m, ln)| m == mod_id && *ln == line_num)
                && with_global_runtime(|rt| {
                    rt.exceptions()
                        .profiler()
                        .top_frame_kind_and_module()
                        .is_some_and(|(k, m)| m == mod_id && k != ProfileNodeKind::Module)
                })
            {
                return 0;
            }
            let rc = handle_m13_prof_leave_op(spec, mod_id, src_file, s3 == 1 || s3 == 3);
            if kind == ProfileNodeKind::Paragraph && s3 == 0 {
                lock_m13().prof_last_para_leave = Some((String::from(mod_id), line_num));
            }
            rc
        }
    }
}

/// Handles profiling frame-enter opcode `0x103`.
///
/// # Arguments
///
/// * `spec` - Decoded [`coblang_rt_core::exceptions::ProfileFrameSpec`].
/// * `src_file` - Call-site source filename.
/// * `site_u` - 1-based call-site line number.
/// * `s3` - Alternate-fallthrough skip flag (`1` when fallthrough).
pub(super) fn handle_m13_prof_enter_op(
    spec: coblang_rt_core::exceptions::ProfileFrameSpec<'_>,
    src_file: &str,
    site_u: u32,
    s3: i64,
) -> i32 {
    use coblang_rt_core::exceptions::ProfileNodeKind;
    let kind = spec.kind;
    lock_m13().prof_last_para_leave = None;
    let (ovf_err, trace_line) = with_global_runtime(|rt| {
        if !is_prof_env_enabled(rt) {
            return (None, None);
        }
        if s3 == 1
            && rt
                .exceptions_mut()
                .profiler_mut()
                .consume_alt_fallthrough_skip()
        {
            return (None, None);
        }
        if let Some(md) = rt
            .lookup_env("COB_PROF_MAX_DEPTH")
            .and_then(|s| s.trim().parse::<usize>().ok())
        {
            rt.exceptions_mut().profiler_mut().set_max_depth(md);
        }
        let want_live = is_prof_trace_enabled(rt);
        let p = rt.exceptions_mut().profiler_mut();
        let fid = p.register_full_frame(spec);
        if matches!(kind, ProfileNodeKind::Section | ProfileNodeKind::Entry) {
            p.record_hit(fid);
            return (None, None);
        }
        let res = p.enter_frame_tick(fid, src_file, site_u);
        let tl = if res.is_ok() && want_live {
            p.format_stack_trace_line("ENTER")
        } else {
            None
        };
        (res.err(), tl)
    });
    if let Some(warn_msg) = ovf_err {
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(warn_msg.as_bytes());
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    } else if let Some(tl) = trace_line {
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(tl.as_bytes());
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    }
    0
}

/// Unwinds all remaining active `-fprof` frames (`0x105`) and writes the CSV report.
///
/// # Arguments
///
/// * `mod_id` - Default module stem.
/// * `src_file` - Source filename for `$f` substitution.
pub(super) fn handle_m13_prof_flush_all(mod_id: &str, src_file: &str) -> i32 {
    let exit_traces = with_global_runtime(|rt| {
        if !is_prof_env_enabled(rt) {
            return Vec::new();
        }
        let want_live = is_prof_trace_enabled(rt);
        let p = rt.exceptions_mut().profiler_mut();
        let mut traces = Vec::new();
        loop {
            let cur_tl = if want_live {
                p.format_stack_trace_line("EXIT")
            } else {
                None
            };
            if !p.pop_top_frame_tick() {
                break;
            }
            if let Some(tl) = cur_tl {
                traces.push(tl);
            }
        }
        traces
    });
    for tl in exit_traces {
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(tl.as_bytes());
    }
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    flush_prof_csv_report(mod_id, src_file);
    0
}

/// Pops active `-fprof` frames up to `spec` (`0x104`), flushing CSV if the root module exited.
///
/// # Arguments
///
/// * `spec` - Exiting [`coblang_rt_core::exceptions::ProfileFrameSpec`].
/// * `mod_id` - Default module stem.
/// * `src_file` - Source filename.
/// * `auto_flush` - Whether root exit triggers CSV emission.
pub(super) fn handle_m13_prof_leave_op(
    spec: coblang_rt_core::exceptions::ProfileFrameSpec<'_>,
    mod_id: &str,
    src_file: &str,
    auto_flush: bool,
) -> i32 {
    let (trace_lines, should_flush) = with_global_runtime(|rt| {
        if !is_prof_env_enabled(rt) {
            return (Vec::new(), false);
        }
        let want_live = is_prof_trace_enabled(rt);
        let p = rt.exceptions_mut().profiler_mut();
        let fid = p.register_full_frame(spec);
        let mut traces = Vec::new();
        loop {
            let top_matches = p.top_frame_id() == Some(fid);
            let cur_tl = if want_live {
                p.format_stack_trace_line("EXIT")
            } else {
                None
            };
            if !p.pop_top_frame_tick() {
                break;
            }
            if let Some(tl) = cur_tl {
                traces.push(tl);
            }
            if top_matches {
                break;
            }
        }
        let empty_after = p.format_stack_trace_line("EXIT").is_none();
        (traces, auto_flush && empty_after && p.can_emit_csv())
    });
    for tl in trace_lines {
        let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.write_all(tl.as_bytes());
    }
    let _ignored = crate::cob_lifecycle_abi::HostStderrWriter.flush();
    if should_flush && !crate::is_run_unit_initialized() {
        flush_prof_csv_report(mod_id, src_file);
    }
    0
}
