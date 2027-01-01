//! WebAssembly and embedded host C-ABI staging hooks for `MemoryVfs` datasets,
//! virtualized `stdin`/`stdout`/`stderr` ring buffers, wall-clock injection,
//! `SYSTEM` command sandboxing, and `24x80` UTF-8 screen framebuffer snapshots.

use std::collections::VecDeque;
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use coblang_fileio::{VirtualFsBackend, global_memory_vfs};

/// Host callback invoked for COBOL `CALL "SYSTEM"` inside sandboxed WebAssembly guests.
pub type WasmSystemCommandHookFn = fn(&str) -> i32;

/// Force-toggle routing `coblang-rt-abi` file connectors through [`global_memory_vfs`].
static FORCE_MEMORY_VFS: AtomicBool =
    AtomicBool::new(cfg!(all(target_family = "wasm", target_os = "unknown")));

/// Force-toggle routing `DISPLAY` and `ACCEPT` through in-memory virtual stdio ring buffers.
static VIRTUAL_STDIO_ENABLED: AtomicBool =
    AtomicBool::new(cfg!(all(target_family = "wasm", target_os = "unknown")));

/// Synchronized virtual `stdin` / `stdout` / `stderr` buffers and host command callback.
#[derive(Default)]
struct WasmHostIoState {
    /// Captured `stdout` bytes awaiting `coblang_rt_wasm_take_stdout`.
    stdout_buf: VecDeque<u8>,
    /// Captured `stderr` bytes awaiting `coblang_rt_wasm_take_stderr`.
    stderr_buf: VecDeque<u8>,
    /// Queued `stdin` bytes fed via `coblang_rt_wasm_feed_stdin`.
    stdin_buf: VecDeque<u8>,
    /// Scratch contiguous line buffer supporting `BufRead` over `stdin_buf`.
    stdin_scratch: Vec<u8>,
    /// Optional host callback handling `CALL "SYSTEM"`.
    system_cmd_hook: Option<WasmSystemCommandHookFn>,
}

/// Returns the singleton [`WasmHostIoState`] mutex.
fn wasm_host_io_slot() -> &'static Mutex<WasmHostIoState> {
    /// Lazily initialized virtual stdio and host-hook state.
    static SLOT: OnceLock<Mutex<WasmHostIoState>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(WasmHostIoState::default()))
}

/// Executes `f` with exclusive access to [`WasmHostIoState`].
///
/// # Arguments
///
/// * `f` - Closure receiving mutable access to [`WasmHostIoState`].
fn with_wasm_host_io<R>(f: impl FnOnce(&mut WasmHostIoState) -> R) -> R {
    let mut guard = wasm_host_io_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

/// Returns `true` when `fileio_abi` connectors should route through [`global_memory_vfs`].
#[must_use]
pub fn is_memory_vfs_mode_active() -> bool {
    crate::rt_pal::ensure_wasi_pal_initialized();
    FORCE_MEMORY_VFS.load(Ordering::SeqCst)
}

/// Enables or disables routing `fileio_abi` connectors through [`global_memory_vfs`].
///
/// # Arguments
///
/// * `enabled` - `true` to route all file I/O through [`global_memory_vfs`].
pub fn set_force_memory_vfs_mode(enabled: bool) {
    FORCE_MEMORY_VFS.store(enabled, Ordering::SeqCst);
}

/// Returns `true` when `DISPLAY` and `ACCEPT` should route through virtual stdio buffers.
#[must_use]
pub fn is_virtual_stdio_enabled() -> bool {
    crate::rt_pal::ensure_wasi_pal_initialized();
    VIRTUAL_STDIO_ENABLED.load(Ordering::SeqCst)
}

/// Enables or disables virtualized `stdin`/`stdout`/`stderr` ring buffering.
///
/// # Arguments
///
/// * `enabled` - `true` to capture `stdout`/`stderr` and consume virtual `stdin`.
pub fn set_virtual_stdio_enabled(enabled: bool) {
    VIRTUAL_STDIO_ENABLED.store(enabled, Ordering::SeqCst);
}

/// Installs or clears the sandboxed `CALL "SYSTEM"` host command callback.
///
/// # Arguments
///
/// * `hook` - Optional host callback returning an exit status code.
pub fn register_wasm_system_command_hook(hook: Option<WasmSystemCommandHookFn>) {
    with_wasm_host_io(|st| st.system_cmd_hook = hook);
}

/// Invokes the registered `CALL "SYSTEM"` host callback, returning `None` when none is installed.
///
/// # Arguments
///
/// * `command` - Trimmed command string passed to `SYSTEM`.
#[must_use]
pub fn invoke_wasm_system_command(command: &str) -> Option<i32> {
    let hook = with_wasm_host_io(|st| st.system_cmd_hook)?;
    Some(hook(command))
}

/// Clears all buffered virtual `stdout`, `stderr`, and `stdin` bytes.
pub fn reset_virtual_stdio_buffers() {
    with_wasm_host_io(|st| {
        st.stdout_buf.clear();
        st.stderr_buf.clear();
        st.stdin_buf.clear();
        st.stdin_scratch.clear();
    });
}

/// Appends raw bytes to the virtual `stdin` queue.
///
/// # Arguments
///
/// * `bytes` - UTF-8 / raw input bytes to enqueue.
pub fn feed_virtual_stdin_bytes(bytes: &[u8]) {
    with_wasm_host_io(|st| st.stdin_buf.extend(bytes));
}

/// Pops a single byte from the virtual `stdin` queue, if available.
#[must_use]
pub fn pop_virtual_stdin_byte() -> Option<u8> {
    with_wasm_host_io(|st| st.stdin_buf.pop_front())
}

/// Writer appending bytes into the virtual `stdout` ring buffer.
#[derive(Debug, Default, Clone, Copy)]
pub struct VirtualStdoutWriter;

impl Write for VirtualStdoutWriter {
    /// Appends `buf` into the virtual `stdout` queue.
    ///
    /// # Arguments
    ///
    /// * `buf` - Byte slice written to virtual `stdout`.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        with_wasm_host_io(|st| st.stdout_buf.extend(buf));
        Ok(buf.len())
    }

    /// No-op flush for in-memory virtual `stdout`.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Writer appending bytes into the virtual `stderr` ring buffer.
#[derive(Debug, Default, Clone, Copy)]
pub struct VirtualStderrWriter;

impl Write for VirtualStderrWriter {
    /// Appends `buf` into the virtual `stderr` queue.
    ///
    /// # Arguments
    ///
    /// * `buf` - Byte slice written to virtual `stderr`.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        with_wasm_host_io(|st| st.stderr_buf.extend(buf));
        Ok(buf.len())
    }

    /// No-op flush for in-memory virtual `stderr`.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Buffered reader draining lines and bytes from the virtual `stdin` queue.
#[derive(Debug, Default)]
pub struct VirtualStdinReader {
    /// Local contiguous buffer filled from the shared virtual `stdin` queue.
    local: Vec<u8>,
    /// Read cursor inside `local`.
    pos: usize,
}

impl VirtualStdinReader {
    /// Pulls any newly queued bytes from [`wasm_host_io_slot`] when `local` is exhausted.
    fn refill_if_empty(&mut self) {
        if self.pos >= self.local.len() {
            self.local.clear();
            self.pos = 0;
            with_wasm_host_io(|st| {
                self.local.reserve(st.stdin_buf.len());
                while let Some(b) = st.stdin_buf.pop_front() {
                    self.local.push(b);
                }
            });
        }
    }

    /// Pushes unconsumed bytes in `self.local[self.pos..]` back to the front of the shared queue on drop.
    fn restore_unconsumed(&mut self) {
        let rem = self.local.get(self.pos..).unwrap_or(&[]);
        if !rem.is_empty() {
            with_wasm_host_io(|st| {
                for &b in rem.iter().rev() {
                    st.stdin_buf.push_front(b);
                }
            });
        }
        self.local.clear();
        self.pos = 0;
    }
}

impl Drop for VirtualStdinReader {
    /// Preserves any unconsumed lookahead bytes back in the global virtual `stdin` queue.
    fn drop(&mut self) {
        self.restore_unconsumed();
    }
}

impl Read for VirtualStdinReader {
    /// Reads up to `buf.len()` bytes from virtual `stdin` into `buf`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination byte buffer filled from virtual `stdin`.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.refill_if_empty();
        let avail = self.local.get(self.pos..).unwrap_or(&[]);
        let n = avail.len().min(buf.len());
        let _ignored = buf
            .get_mut(..n)
            .zip(avail.get(..n))
            .map(|(dst, src)| dst.copy_from_slice(src));
        self.pos += n;
        Ok(n)
    }
}

impl BufRead for VirtualStdinReader {
    /// Returns the buffered unread slice of virtual `stdin`.
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.refill_if_empty();
        Ok(self.local.get(self.pos..).unwrap_or(&[]))
    }

    /// Advances the read cursor by `amt` bytes.
    ///
    /// # Arguments
    ///
    /// * `amt` - Number of buffered bytes consumed from [`Self::fill_buf`].
    fn consume(&mut self, amt: usize) {
        self.pos = (self.pos.saturating_add(amt)).min(self.local.len());
    }
}

/// Drains up to `dst_cap` bytes from `queue` into `dst_ptr`, supporting `(null, 0)` length probes.
///
/// # Arguments
///
/// * `queue` - Source byte deque (`stdout` or `stderr`).
/// * `dst_ptr` - Destination byte buffer (may be null only when `dst_cap == 0`).
/// * `dst_cap` - Destination buffer capacity in bytes.
/// * `out_len` - Non-null output slot receiving available length (on probe) or drained byte count.
///
/// # Safety
///
/// Non-null `out_len` must be writable for `u64`, and when `dst_cap > 0`, non-null `dst_ptr` must reference at least `dst_cap` writable bytes.
#[expect(
    unsafe_code,
    reason = "Audited shared ring-buffer drain helper for C-ABI virtual stdio exports."
)]
unsafe fn drain_deque_to_raw(
    queue: &mut VecDeque<u8>,
    dst_ptr: *mut u8,
    dst_cap: u64,
    out_len: *mut u64,
) -> i32 {
    if out_len.is_null() {
        return -1;
    }
    if dst_cap == 0 {
        if !dst_ptr.is_null() {
            // SAFETY: Validated non-null `out_len`.
            unsafe {
                *out_len = 0;
            }
            return 0;
        }
        // SAFETY: Validated non-null `out_len`; size-probe mode reports total queued bytes without draining.
        unsafe {
            *out_len = queue.len() as u64;
        }
        return 0;
    }
    if dst_ptr.is_null() {
        return -1;
    }
    let cap = usize::try_from(dst_cap).unwrap_or(usize::MAX);
    let take = queue.len().min(cap);
    // SAFETY: Caller guarantees non-null `dst_ptr` points to `dst_cap >= take` writable bytes.
    let dst_slice = unsafe { core::slice::from_raw_parts_mut(dst_ptr, take) };
    for slot in dst_slice {
        *slot = queue.pop_front().unwrap_or(0);
    }
    // SAFETY: Validated non-null `out_len`.
    unsafe {
        *out_len = take as u64;
    }
    0
}

/// Decodes a UTF-8 path slice from `(path_ptr, path_len)`.
///
/// # Arguments
///
/// * `path_ptr` - UTF-8 path bytes pointer.
/// * `path_len` - Byte length of `path_ptr` (`> 0`).
///
/// # Safety
///
/// When `path_len > 0` and `path_ptr` is non-null, `path_ptr` must reference `path_len` readable bytes valid for lifetime `'a`.
#[expect(
    unsafe_code,
    reason = "Audited UTF-8 path extraction for `coblang_rt_vfs_*` C-ABI exports."
)]
unsafe fn decode_vfs_path<'a>(path_ptr: *const u8, path_len: u64) -> Option<&'a Path> {
    let len = usize::try_from(path_len)
        .ok()
        .filter(|&n| n > 0 && !path_ptr.is_null())?;
    // SAFETY: Caller guarantees non-null `path_ptr` points to `len` readable bytes.
    let raw = unsafe { core::slice::from_raw_parts(path_ptr, len) };
    let text = core::str::from_utf8(raw).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    Some(Path::new(text))
}

/// Mounts or replaces a virtual file inside [`global_memory_vfs`] (`0` on success, `-1` on invalid arguments).
///
/// # Arguments
///
/// * `path_ptr` - UTF-8 virtual file path bytes.
/// * `path_len` - Byte length of `path_ptr`.
/// * `data_ptr` - File payload pointer (may be null when `data_len == 0`).
/// * `data_len` - Byte length of `data_ptr`.
///
/// # Safety
///
/// `(path_ptr, path_len)` and (when `data_len > 0`) `(data_ptr, data_len)` must reference readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_vfs_mount_file` C-ABI host staging symbol."
)]
pub unsafe extern "C" fn coblang_rt_vfs_mount_file(
    path_ptr: *const u8,
    path_len: u64,
    data_ptr: *const u8,
    data_len: u64,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Some(path) = (unsafe { decode_vfs_path(path_ptr, path_len) }) else {
        return -1;
    };
    if data_len > 0x7FFF_FFFF {
        return -1;
    }
    let dlen = usize::try_from(data_len).unwrap_or(0);
    let payload: &[u8] = if dlen == 0 {
        &[]
    } else if data_ptr.is_null() {
        return -1;
    } else {
        // SAFETY: Validated non-null `data_ptr` and `dlen` bytes.
        unsafe { core::slice::from_raw_parts(data_ptr, dlen) }
    };
    global_memory_vfs().mount_file(path, payload);
    0
}

/// Reads a virtual file from [`global_memory_vfs`] into `dst_ptr` (`0` on success, `-2` if `dst_cap` is too small, `-1` if missing/invalid).
///
/// Passing `dst_ptr = null` and `dst_cap = 0` queries the file's byte length into `*out_len` and returns `0`.
///
/// # Arguments
///
/// * `path_ptr` - UTF-8 virtual file path bytes.
/// * `path_len` - Byte length of `path_ptr`.
/// * `dst_ptr` - Destination buffer pointer (nullable when `dst_cap == 0`).
/// * `dst_cap` - Destination buffer capacity in bytes.
/// * `out_len` - Non-null output slot receiving the virtual file's byte length.
///
/// # Safety
///
/// `out_len` must be a valid writable `*mut u64`, `(path_ptr, path_len)` must be readable, and
/// when `dst_cap > 0`, `dst_ptr` must reference `dst_cap` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_vfs_read_file` C-ABI host staging symbol."
)]
pub unsafe extern "C" fn coblang_rt_vfs_read_file(
    path_ptr: *const u8,
    path_len: u64,
    dst_ptr: *mut u8,
    dst_cap: u64,
    out_len: *mut u64,
) -> i32 {
    if out_len.is_null() {
        return -1;
    }
    // SAFETY: Forwarded from caller preconditions.
    let Some(path) = (unsafe { decode_vfs_path(path_ptr, path_len) }) else {
        return -1;
    };
    let Some(bytes) = global_memory_vfs().read_file(path) else {
        return -1;
    };
    let total = bytes.len() as u64;
    // SAFETY: Validated non-null `out_len`.
    unsafe {
        *out_len = total;
    }
    if dst_ptr.is_null() && dst_cap == 0 {
        return 0;
    }
    if dst_cap < total {
        return -2;
    }
    if total == 0 {
        return 0;
    }
    if dst_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `dst_ptr` with `dst_cap >= bytes.len()` writable bytes.
    let dst_slice = unsafe { core::slice::from_raw_parts_mut(dst_ptr, bytes.len()) };
    dst_slice.copy_from_slice(&bytes);
    0
}

/// Removes `path` from [`global_memory_vfs`] (`0` on success, `-1` if missing or invalid).
///
/// # Arguments
///
/// * `path_ptr` - UTF-8 virtual file path bytes.
/// * `path_len` - Byte length of `path_ptr`.
///
/// # Safety
///
/// When `path_len > 0` and `path_ptr` is non-null, `path_ptr` must reference `path_len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_vfs_unlink` C-ABI host staging symbol."
)]
pub unsafe extern "C" fn coblang_rt_vfs_unlink(path_ptr: *const u8, path_len: u64) -> i32 {
    // SAFETY: Forwarded from caller preconditions.
    let Some(path) = (unsafe { decode_vfs_path(path_ptr, path_len) }) else {
        return -1;
    };
    if global_memory_vfs().unlink_file(path).is_ok() {
        0
    } else {
        -1
    }
}

/// Clears all files stored in [`global_memory_vfs`].
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_vfs_reset` C-ABI host staging symbol."
)]
pub extern "C" fn coblang_rt_vfs_reset() {
    global_memory_vfs().reset_all();
}

/// Drains captured virtual `stdout` bytes into `dst_ptr` (`(null, 0)` queries available byte count).
///
/// # Arguments
///
/// * `dst_ptr` - Destination buffer pointer (nullable when `dst_cap == 0`).
/// * `dst_cap` - Maximum bytes to drain.
/// * `out_len` - Non-null output byte-length slot.
///
/// # Safety
///
/// `out_len` must be writable, and when `dst_cap > 0`, non-null `dst_ptr` must reference `dst_cap` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_wasm_take_stdout` C-ABI symbol."
)]
pub unsafe extern "C" fn coblang_rt_wasm_take_stdout(
    dst_ptr: *mut u8,
    dst_cap: u64,
    out_len: *mut u64,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions under `wasm_host_io_slot` lock.
    with_wasm_host_io(|st| unsafe {
        drain_deque_to_raw(&mut st.stdout_buf, dst_ptr, dst_cap, out_len)
    })
}

/// Drains captured virtual `stderr` bytes into `dst_ptr` (`(null, 0)` queries available byte count).
///
/// # Arguments
///
/// * `dst_ptr` - Destination buffer pointer (nullable when `dst_cap == 0`).
/// * `dst_cap` - Maximum bytes to drain.
/// * `out_len` - Non-null output byte-length slot.
///
/// # Safety
///
/// `out_len` must be writable, and when `dst_cap > 0`, non-null `dst_ptr` must reference `dst_cap` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_wasm_take_stderr` C-ABI symbol."
)]
pub unsafe extern "C" fn coblang_rt_wasm_take_stderr(
    dst_ptr: *mut u8,
    dst_cap: u64,
    out_len: *mut u64,
) -> i32 {
    // SAFETY: Forwarded from caller preconditions under `wasm_host_io_slot` lock.
    with_wasm_host_io(|st| unsafe {
        drain_deque_to_raw(&mut st.stderr_buf, dst_ptr, dst_cap, out_len)
    })
}

/// Appends `src_len` input bytes into the virtual `stdin` ring buffer (`0` on success, `-1` on null/overflow).
///
/// # Arguments
///
/// * `src_ptr` - Source byte slice pointer (nullable when `src_len == 0`).
/// * `src_len` - Byte length to enqueue.
///
/// # Safety
///
/// When `src_len > 0` and non-null, `src_ptr` must reference `src_len` readable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_wasm_feed_stdin` C-ABI symbol."
)]
pub unsafe extern "C" fn coblang_rt_wasm_feed_stdin(src_ptr: *const u8, src_len: u64) -> i32 {
    if src_len > 0x7FFF_FFFF {
        return -1;
    }
    let len = usize::try_from(src_len).unwrap_or(0);
    if len == 0 {
        return 0;
    }
    if src_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `src_ptr` with `len` readable bytes.
    let slice = unsafe { core::slice::from_raw_parts(src_ptr, len) };
    feed_virtual_stdin_bytes(slice);
    0
}

/// Updates the host UTC wall-clock snapshot exposed to `ACCEPT FROM DATE/TIME` and `FUNCTION CURRENT-DATE`.
///
/// # Arguments
///
/// * `unix_secs` - Seconds since `1970-01-01T00:00:00Z`.
/// * `subsec_nanos` - Subsecond nanoseconds (`0..=999_999_999`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_wasm_set_unix_clock` C-ABI symbol."
)]
pub extern "C" fn coblang_rt_wasm_set_unix_clock(unix_secs: i64, subsec_nanos: u32) {
    coblang_common::set_static_unix_clock_override(Some((unix_secs, subsec_nanos)));
}

/// Copies the active `SCREEN SECTION` UTF-8 text framebuffer snapshot (`24x80` newline-delimited rows)
/// into `dst_ptr` (`0` on success, `-2` if `dst_cap` is too small, `-1` on invalid pointers).
///
/// Passing `dst_ptr = null` and `dst_cap = 0` queries the UTF-8 snapshot byte length into `*out_len`.
///
/// # Arguments
///
/// * `dst_ptr` - Destination UTF-8 byte buffer (nullable when `dst_cap == 0`).
/// * `dst_cap` - Destination buffer byte capacity.
/// * `out_len` - Non-null output slot receiving snapshot UTF-8 byte length.
///
/// # Safety
///
/// `out_len` must be writable, and when `dst_cap > 0`, non-null `dst_ptr` must reference `dst_cap` writable bytes.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_wasm_screen_snapshot_utf8` C-ABI symbol."
)]
pub unsafe extern "C" fn coblang_rt_wasm_screen_snapshot_utf8(
    dst_ptr: *mut u8,
    dst_cap: u64,
    out_len: *mut u64,
) -> i32 {
    if out_len.is_null() {
        return -1;
    }
    let snap = crate::screen_abi::current_screen_snapshot_utf8();
    let bytes = snap.as_bytes();
    let total = bytes.len() as u64;
    // SAFETY: Validated non-null `out_len`.
    unsafe {
        *out_len = total;
    }
    if dst_ptr.is_null() && dst_cap == 0 {
        return 0;
    }
    if dst_cap < total {
        return -2;
    }
    if dst_ptr.is_null() {
        return -1;
    }
    // SAFETY: Validated non-null `dst_ptr` with `dst_cap >= bytes.len()` writable bytes.
    let dst_slice = unsafe { core::slice::from_raw_parts_mut(dst_ptr, bytes.len()) };
    dst_slice.copy_from_slice(bytes);
    0
}

/// Pre-initializes all built-in `CBL_*` / `C$*` subroutines, file-handler hooks, and static TU registrations.
///
/// Allows build-time WebAssembly snapshotters (`-fwasm-preinit` / `wizer.initialize`)
/// to snapshot linear memory for sub-50-microsecond cold starts.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_wasm_preinit` C-ABI symbol for `wizer.initialize`."
)]
pub extern "C" fn coblang_rt_wasm_preinit() {
    crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
}

/// Atomic counter monotonically identifying `CBL_GC_FORK` invocations within a WebAssembly guest.
static WASM_FORK_CALL_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Latch suppressing `DISPLAY` / `printf` output while a forked child WebAssembly instance replays up to its target `CBL_GC_FORK`.
static WASM_FORK_REPLAY_SUPPRESS_IO: AtomicBool = AtomicBool::new(false);

/// Monotonic nonce disambiguating guest-to-host RPC request filenames inside `COBLANG_WASM_HOST_RPC_DIR`.
static WASM_RPC_REQ_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Monotonic token counter disambiguating file-level advisory locks held within or across WebAssembly sandboxes.
static WASM_FLOCK_TOKEN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Maximum 1ms poll spins waiting for `<req>.done` inside [`send_wasm_host_rpc_full_in_dir`].
static WASM_RPC_MAX_SPINS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(60_000);

/// Maximum 1ms poll spins waiting for `<lock_root>/.mtx` inside [`with_wasm_fs_lock_table`].
static WASM_LOCK_MAX_SPINS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(5_000);

/// Optional virtual guest PID override (`0` = unset) honored on both native test harnesses and WebAssembly guests.
static WASM_GUEST_PID_OVERRIDE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Sets or clears (`0`) the virtual guest PID override used by WebAssembly RPC and lock-table coordinators.
///
/// # Arguments
///
/// * `pid` - Non-zero virtual PID override, or `0` to fall back to [`coblang_common::current_process_id_or_sandbox`].
pub fn set_wasm_guest_pid_override(pid: u32) {
    WASM_GUEST_PID_OVERRIDE.store(pid, Ordering::SeqCst);
    coblang_common::set_wasm_virtual_pid_override(pid);
}

/// Returns the active WebAssembly virtual guest PID override when non-zero, or [`coblang_common::current_process_id_or_sandbox`].
#[must_use]
pub fn active_wasm_guest_pid() -> u32 {
    let ov = WASM_GUEST_PID_OVERRIDE.load(Ordering::SeqCst);
    if ov != 0 {
        ov
    } else {
        coblang_common::current_process_id_or_sandbox()
    }
}

/// Overrides the RPC response and filesystem mutex spin-wait thresholds for deterministic testing.
///
/// # Arguments
///
/// * `rpc_max_spins` - Maximum 1ms spins before [`send_wasm_host_rpc_full_in_dir`] times out (`60_000` default).
/// * `lock_max_spins` - Maximum 1ms spins before [`with_wasm_fs_lock_table`] breaks a stale `.mtx` (`5_000` default).
#[doc(hidden)]
pub fn set_wasm_host_spin_limits(rpc_max_spins: u32, lock_max_spins: u32) {
    WASM_RPC_MAX_SPINS.store(rpc_max_spins, Ordering::SeqCst);
    WASM_LOCK_MAX_SPINS.store(lock_max_spins, Ordering::SeqCst);
}

/// Returns `true` when this WebAssembly guest is currently replaying pre-fork initialization statements
/// prior to reaching its target `CBL_GC_FORK` call (`COBLANG_WASM_FORK_TARGET_SEQ`).
#[must_use]
pub fn is_wasm_fork_replay_io_suppressed() -> bool {
    WASM_FORK_REPLAY_SUPPRESS_IO.load(Ordering::SeqCst)
}

/// Initializes WebAssembly fork-child replay state from `COBLANG_WASM_FORK_TARGET_SEQ` and
/// `COBLANG_WASM_FORK_PARENT_PID` at `cob_init` startup.
pub fn init_wasm_fork_replay_from_env() {
    WASM_FORK_CALL_SEQ.store(0, Ordering::SeqCst);
    let target_seq = crate::rt_pal::rt_env_var("COBLANG_WASM_FORK_TARGET_SEQ")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    if target_seq > 0 {
        WASM_FORK_REPLAY_SUPPRESS_IO.store(true, Ordering::SeqCst);
        if let Some(parent_pid) = crate::rt_pal::rt_env_var("COBLANG_WASM_FORK_PARENT_PID")
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&p| p != 0)
        {
            set_wasm_guest_pid_override(parent_pid);
        }
    } else {
        WASM_FORK_REPLAY_SUPPRESS_IO.store(false, Ordering::SeqCst);
        set_wasm_guest_pid_override(0);
    }
}

/// Encodes raw bytes as lowercase hexadecimal ASCII digits for safe TSV RPC framing.
///
/// # Arguments
///
/// * `bytes` - Arbitrary payload bytes to hex-encode.
#[must_use]
pub fn hex_encode_rpc_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let hi = b >> 4;
        let lo = b & 0x0F;
        out.push(char::from(if hi < 10 {
            b'0' + hi
        } else {
            b'a' + (hi - 10)
        }));
        out.push(char::from(if lo < 10 {
            b'0' + lo
        } else {
            b'a' + (lo - 10)
        }));
    }
    out
}

/// Decodes a lowercase/uppercase hexadecimal string emitted by [`hex_encode_rpc_bytes`].
///
/// # Arguments
///
/// * `hex` - Even-length ASCII hex string.
#[must_use]
pub fn hex_decode_rpc_bytes(hex: &str) -> Option<Vec<u8>> {
    let bytes = hex.trim().as_bytes();
    let nibble = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut iter = bytes.iter().copied();
    while let Some(hi_ch) = iter.next() {
        let lo_ch = iter.next()?;
        out.push((nibble(hi_ch)? << 4) | nibble(lo_ch)?);
    }
    Some(out)
}

/// Sends a single preopened-directory RPC request into `rpc_dir` and blocks until the host watcher writes `<req>.done`,
/// returning `(status_or_pid, stdout_bytes, stderr_bytes)`.
///
/// # Arguments
///
/// * `rpc_dir` - Host-watched `.coblang_host_rpc` directory path.
/// * `op` - Operation verb (`"EXEC"`, `"FORK"`, or `"WAITPID"`).
/// * `arg` - Primary string operand.
/// * `stdin_bytes` - Optional stdin bytes piped into `"EXEC"`.
/// * `capture_stdout` - Whether `"EXEC"` captures child stdout for the caller rather than forwarding to guest stdout.
#[must_use]
pub fn send_wasm_host_rpc_full_in_dir(
    rpc_dir: &Path,
    op: &str,
    arg: &str,
    stdin_bytes: Option<&[u8]>,
    capture_stdout: bool,
) -> Option<(i32, Vec<u8>, Vec<u8>)> {
    let _ignored = crate::rt_pal::rt_fs_create_dir_all(rpc_dir);
    let pid = active_wasm_guest_pid();
    let seq = WASM_RPC_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    let stem = format!("req_{pid}_{seq}");
    let tmp_path = rpc_dir.join(format!("{stem}.tmp"));
    let req_path = rpc_dir.join(format!("{stem}.req"));
    let done_path = rpc_dir.join(format!("{stem}.done"));

    let stdin_field = stdin_bytes.map_or_else(|| String::from("-"), hex_encode_rpc_bytes);
    let cap_field = if capture_stdout { "1" } else { "0" };
    let mut payload = format!(
        "{op}\n{}\n{cap_field}\n{stdin_field}\n",
        hex_encode_rpc_bytes(arg.as_bytes())
    );
    let env_snap: Vec<(String, String)> = coblang_rt_core::with_global_runtime(|rt| {
        rt.env_overrides()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    });
    for (k, v) in env_snap {
        payload.push_str("ENV\t");
        payload.push_str(&hex_encode_rpc_bytes(k.as_bytes()));
        payload.push('\t');
        payload.push_str(&hex_encode_rpc_bytes(v.as_bytes()));
        payload.push('\n');
    }
    crate::rt_pal::rt_fs_write(&tmp_path, payload.as_bytes())
        .and_then(|()| {
            retry_transient_rpc_io(40, 2, &mut || {
                crate::rt_pal::rt_fs_rename(&tmp_path, &req_path)
            })
        })
        .ok()?;

    let max_spins = WASM_RPC_MAX_SPINS.load(Ordering::Relaxed);
    let mut spins = 0_u32;
    while !crate::rt_pal::rt_fs_is_file(&done_path) {
        spins = spins.saturating_add(1);
        if spins > max_spins {
            let _ignored = crate::rt_pal::rt_fs_remove_file(&req_path);
            return None;
        }
        crate::rt_pal::rt_sleep_ms(1);
    }
    let resp_text = retry_transient_rpc_io(40, 2, &mut || {
        crate::rt_pal::rt_fs_read_to_string(&done_path)
    })
    .ok()?;
    let _ignored = crate::rt_pal::rt_fs_remove_file(&done_path);
    let mut lines = resp_text.lines();
    let rc = lines.next()?.trim().parse::<i32>().ok()?;
    let out_bytes = lines
        .next()
        .and_then(hex_decode_rpc_bytes)
        .unwrap_or_default();
    let err_bytes = lines
        .next()
        .and_then(hex_decode_rpc_bytes)
        .unwrap_or_default();
    Some((rc, out_bytes, err_bytes))
}

/// Sends a single preopened-directory RPC request into `rpc_dir` and blocks until the host watcher writes `<req>.done`.
///
/// # Arguments
///
/// * `rpc_dir` - Host-watched `.coblang_host_rpc` directory path.
/// * `op` - Operation verb (`"EXEC"`, `"FORK"`, or `"WAITPID"`).
/// * `arg` - Primary string operand.
/// * `stdin_bytes` - Optional stdin bytes piped into `"EXEC"`.
/// * `capture_stdout` - Whether `"EXEC"` captures child stdout into the response.
#[must_use]
pub fn send_wasm_host_rpc_in_dir(
    rpc_dir: &Path,
    op: &str,
    arg: &str,
    stdin_bytes: Option<&[u8]>,
    capture_stdout: bool,
) -> Option<(i32, Vec<u8>)> {
    let (rc, out, _) =
        send_wasm_host_rpc_full_in_dir(rpc_dir, op, arg, stdin_bytes, capture_stdout)?;
    Some((rc, out))
}

/// Executes a host command (`CALL "SYSTEM"` or `<`/`>`/`|` pipe) via `COBLANG_WASM_HOST_RPC_DIR` when active.
///
/// # Arguments
///
/// * `command` - Shell command string.
/// * `stdin_bytes` - Optional stdin bytes to feed into `command`.
/// * `capture_stdout` - `true` to capture and return stdout bytes; `false` to write child stdout to guest stdout.
#[must_use]
pub fn try_wasm_host_rpc_exec(
    command: &str,
    stdin_bytes: Option<&[u8]>,
    capture_stdout: bool,
) -> Option<(i32, Vec<u8>)> {
    let dir = crate::rt_pal::rt_env_var("COBLANG_WASM_HOST_RPC_DIR")?;
    if dir.trim().is_empty() {
        return None;
    }
    let _ignored = crate::rt_pal::rt_stdout().flush();
    let _ignored = crate::rt_pal::rt_stderr().flush();
    let (rc, out_bytes, err_bytes) = send_wasm_host_rpc_full_in_dir(
        Path::new(dir.trim()),
        "EXEC",
        command,
        stdin_bytes,
        capture_stdout,
    )?;
    if !capture_stdout && !out_bytes.is_empty() {
        let _ignored = crate::rt_pal::rt_stdout().write_all(&out_bytes);
        let _ignored = crate::rt_pal::rt_stdout().flush();
    }
    if !err_bytes.is_empty() {
        let _ignored = crate::rt_pal::rt_stderr().write_all(&err_bytes);
        let _ignored = crate::rt_pal::rt_stderr().flush();
    }
    Some((rc, out_bytes))
}

/// Performs deterministic WebAssembly `CBL_GC_FORK` via pre-fork replay (`COBLANG_WASM_FORK_TARGET_SEQ`).
///
/// Coordinates through `COBLANG_WASM_HOST_RPC_DIR`, returning `0` in the child, `child_pid > 0` in the parent,
/// or `-1` when unavailable.
#[must_use]
pub fn try_wasm_host_rpc_fork() -> Option<i32> {
    let seq = WASM_FORK_CALL_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let target_seq = crate::rt_pal::rt_env_var("COBLANG_WASM_FORK_TARGET_SEQ")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    if target_seq > 0 && seq == target_seq {
        WASM_FORK_REPLAY_SUPPRESS_IO.store(false, Ordering::SeqCst);
        set_wasm_guest_pid_override(0);
        return Some(0);
    }
    let dir = crate::rt_pal::rt_env_var("COBLANG_WASM_HOST_RPC_DIR")?;
    if dir.trim().is_empty() {
        return None;
    }
    let parent_pid = active_wasm_guest_pid();
    let arg = format!("{seq}:{parent_pid}");
    let (child_pid, _) =
        send_wasm_host_rpc_in_dir(Path::new(dir.trim()), "FORK", &arg, None, false)?;
    (child_pid > 0).then_some(child_pid)
}

/// Joins a forked WebAssembly child instance (`CBL_GC_WAITPID`) via `COBLANG_WASM_HOST_RPC_DIR`.
///
/// # Arguments
///
/// * `child_pid` - Positive child PID returned by [`try_wasm_host_rpc_fork`].
#[must_use]
pub fn try_wasm_host_rpc_waitpid(child_pid: i32) -> Option<i32> {
    if child_pid <= 0 {
        return None;
    }
    let dir = crate::rt_pal::rt_env_var("COBLANG_WASM_HOST_RPC_DIR")?;
    if dir.trim().is_empty() {
        return None;
    }
    let _ignored = crate::rt_pal::rt_stdout().flush();
    let _ignored = crate::rt_pal::rt_stderr().flush();
    let (status, out_bytes, err_bytes) = send_wasm_host_rpc_full_in_dir(
        Path::new(dir.trim()),
        "WAITPID",
        &child_pid.to_string(),
        None,
        false,
    )?;
    if !out_bytes.is_empty() {
        let _ignored = crate::rt_pal::rt_stdout().write_all(&out_bytes);
        let _ignored = crate::rt_pal::rt_stdout().flush();
    }
    if !err_bytes.is_empty() {
        let _ignored = crate::rt_pal::rt_stderr().write_all(&err_bytes);
        let _ignored = crate::rt_pal::rt_stderr().flush();
    }
    Some(status)
}

/// Flushes any `fork_stdio_<pid>.done` sidecars written by completed unwaited WebAssembly fork children
/// into the parent guest's `stdout` and `stderr` streams.
pub fn drain_completed_wasm_fork_stdio() {
    if crate::rt_pal::rt_env_var("COBLANG_WASM_FORK_TARGET_SEQ")
        .is_some_and(|v| !v.trim().is_empty())
    {
        return;
    }
    let Some(dir) = crate::rt_pal::rt_env_var("COBLANG_WASM_HOST_RPC_DIR") else {
        return;
    };
    let rpc_dir = Path::new(dir.trim());
    if dir.trim().is_empty() || !crate::rt_pal::rt_fs_is_dir(rpc_dir) {
        return;
    }
    let entries = crate::rt_pal::rt_fs_read_dir(rpc_dir).unwrap_or_default();
    let mut sidecars: Vec<std::path::PathBuf> = entries
        .into_iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("fork_stdio_"))
                && p.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("done"))
        })
        .collect();
    sidecars.sort();
    for path in sidecars {
        let claim = path.with_extension("drain");
        if crate::rt_pal::rt_fs_rename(&path, &claim).is_err() {
            continue;
        }
        let text_opt =
            retry_transient_rpc_io(20, 2, &mut || crate::rt_pal::rt_fs_read_to_string(&claim)).ok();
        let _cleanup: io::Result<()> = crate::rt_pal::rt_fs_remove_file(&claim);
        let Some(text) = text_opt else {
            continue;
        };
        let mut lines = text.lines();
        if let Some(out_b) = lines.next().and_then(hex_decode_rpc_bytes)
            && !out_b.is_empty()
        {
            let _ignored = crate::rt_pal::rt_stdout().write_all(&out_b);
            let _ignored = crate::rt_pal::rt_stdout().flush();
        }
        if let Some(err_b) = lines.next().and_then(hex_decode_rpc_bytes)
            && !err_b.is_empty()
        {
            let _ignored = crate::rt_pal::rt_stderr().write_all(&err_b);
            let _ignored = crate::rt_pal::rt_stderr().flush();
        }
    }
}

/// Retries a transient `.coblang_host_rpc` filesystem operation up to `retries` times with `sleep_ms` backoff.
///
/// # Arguments
///
/// * `retries` - Maximum retry count after an initial `io::Error`.
/// * `sleep_ms` - Backoff delay in milliseconds between retry attempts.
/// * `op` - Fallible filesystem operation to execute.
///
/// # Errors
///
/// Propagates the final [`io::Error`] when all retry attempts fail.
pub fn retry_transient_rpc_io<T>(
    retries: u32,
    sleep_ms: u64,
    op: &mut dyn FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut remaining = retries;
    loop {
        match op() {
            Ok(val) => return Ok(val),
            Err(err) if remaining == 0 => return Err(err),
            Err(_) => {
                remaining -= 1;
                crate::rt_pal::rt_sleep_ms(sleep_ms);
            }
        }
    }
}

/// Returns the process-wide `(child_pid -> Child)` map for native replay `CBL_GC_FORK` / `CBL_GC_WAITPID`.
#[cfg(not(target_family = "wasm"))]
fn native_fork_children_slot()
-> &'static Mutex<std::collections::BTreeMap<i32, std::process::Child>> {
    /// Lazily initialized registry of active pre-fork replay child processes on native hosts.
    static SLOT: OnceLock<Mutex<std::collections::BTreeMap<i32, std::process::Child>>> =
        OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(std::collections::BTreeMap::new()))
}

/// Performs deterministic native pre-fork child replay (`CBL_GC_FORK`) on non-POSIX hosts (`Windows`)
/// when a COBOL run unit has been initialized by `cob_init`.
///
/// # Arguments
///
/// * `run_unit_active` - `true` when `cob_init` is currently active for the running OS process.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn try_native_replay_fork(run_unit_active: bool) -> Option<i32> {
    let cur_exe = std::env::current_exe().ok();
    try_native_replay_fork_with(run_unit_active, cur_exe.as_deref())
}

/// Performs deterministic native pre-fork child replay (`CBL_GC_FORK`) using `exe_override` as the replay binary.
///
/// # Arguments
///
/// * `run_unit_active` - `true` when `cob_init` is currently active for the running OS process.
/// * `exe_override` - Path to the executable launched for the replay child (`None` returns `None`).
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn try_native_replay_fork_with(
    run_unit_active: bool,
    exe_override: Option<&Path>,
) -> Option<i32> {
    if !run_unit_active {
        return None;
    }
    let seq = WASM_FORK_CALL_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let target_seq = crate::rt_pal::rt_env_var("COBLANG_WASM_FORK_TARGET_SEQ")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    if target_seq > 0 && seq == target_seq {
        WASM_FORK_REPLAY_SUPPRESS_IO.store(false, Ordering::SeqCst);
        set_wasm_guest_pid_override(0);
        return Some(0);
    }
    let exe = exe_override?;
    let parent_pid = coblang_common::current_process_id_or_sandbox();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1))
        .stdin(std::process::Stdio::null())
        .env("COBLANG_WASM_FORK_TARGET_SEQ", seq.to_string())
        .env("COBLANG_WASM_FORK_PARENT_PID", parent_pid.to_string());
    let overrides: Vec<(String, String)> = coblang_rt_core::with_global_runtime(|rt| {
        rt.env_overrides()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    });
    for (k, v) in overrides {
        cmd.env(k, v);
    }
    let child = cmd.spawn().ok()?;
    let child_pid = i32::try_from(child.id()).unwrap_or(i32::MAX);
    let _prev = native_fork_children_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(child_pid, child);
    Some(child_pid)
}

/// Waits for a child process previously spawned by [`try_native_replay_fork`] and returns its exit code (`0..=255`).
///
/// # Arguments
///
/// * `child_pid` - Positive OS process identifier returned by [`try_native_replay_fork`].
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn try_native_replay_waitpid(child_pid: i32) -> Option<i32> {
    let mut child = native_fork_children_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&child_pid)?;
    let code = child.wait().ok().and_then(|st| st.code()).unwrap_or(1);
    Some(code & 0xFF)
}

/// Returns the process-wide list of background `CALL "SYSTEM"` child processes awaiting teardown reaping.
#[cfg(not(target_family = "wasm"))]
fn native_bg_children_slot() -> &'static Mutex<Vec<std::process::Child>> {
    /// Lazily initialized registry of active background `SYSTEM` child processes on native hosts.
    static SLOT: OnceLock<Mutex<Vec<std::process::Child>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(Vec::new()))
}

/// Registers a background `CALL "SYSTEM"` child process to be reaped during run-unit teardown.
///
/// # Arguments
///
/// * `child` - Spawned background child process handle.
#[cfg(not(target_family = "wasm"))]
pub fn register_native_background_child(child: std::process::Child) {
    native_bg_children_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(child);
}

/// Waits for any remaining unwaited children spawned by [`try_native_replay_fork`] or background `SYSTEM` calls during run-unit teardown.
#[cfg(not(target_family = "wasm"))]
pub fn reap_unwaited_native_fork_children() {
    let mut pending: Vec<std::process::Child> = {
        let mut map = native_fork_children_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        core::mem::take(&mut *map).into_values().collect()
    };
    pending.extend(core::mem::take(
        &mut *native_bg_children_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    ));
    for mut child in pending {
        let _waited = child.wait();
    }
}

/// Acquires the atomic directory spin-lock `<lock_root>/.mtx`, executes `f` over `<lock_root>/locks.tsv`,
/// and releases `<lock_root>/.mtx`.
///
/// # Arguments
///
/// * `lock_root` - Shared `.coblang_locks` directory path.
/// * `f` - Closure mutating the parsed `(kind, key, owner_pid, token, exclusive)` lock rows.
fn with_wasm_fs_lock_table<R>(
    lock_root: &Path,
    f: impl FnOnce(&mut Vec<(String, String, u32, u64, bool)>) -> R,
) -> Option<R> {
    crate::rt_pal::rt_fs_create_dir_all(lock_root).ok()?;
    let mtx_dir = lock_root.join(".mtx");
    let max_spins = WASM_LOCK_MAX_SPINS.load(Ordering::Relaxed);
    let mut spins = 0_u32;
    while crate::rt_pal::rt_fs_create_dir(&mtx_dir).is_err() {
        spins = spins.saturating_add(1);
        if spins > max_spins {
            let _ignored = crate::rt_pal::rt_fs_remove_dir(&mtx_dir);
        }
        crate::rt_pal::rt_sleep_ms(1);
    }
    let table_path = lock_root.join("locks.tsv");
    let mut rows: Vec<(String, String, u32, u64, bool)> =
        crate::rt_pal::rt_fs_read_to_string(&table_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let mut it = line.split('\t');
                let kind = String::from(it.next().unwrap_or_default());
                let key = String::from(it.next()?);
                let pid = it.next()?.parse::<u32>().ok()?;
                let tok = it.next()?.parse::<u64>().ok()?;
                let excl = it.next()? == "1";
                Some((kind, key, pid, tok, excl))
            })
            .collect();
    let out = f(&mut rows);
    let mut serialized = String::new();
    for (kind, key, pid, tok, excl) in &rows {
        serialized.push_str(kind);
        serialized.push('\t');
        serialized.push_str(key);
        serialized.push('\t');
        serialized.push_str(&pid.to_string());
        serialized.push('\t');
        serialized.push_str(&tok.to_string());
        serialized.push('\t');
        serialized.push_str(if *excl { "1\n" } else { "0\n" });
    }
    let _ignored = crate::rt_pal::rt_fs_write(&table_path, serialized.as_bytes());
    let _ignored = crate::rt_pal::rt_fs_remove_dir(&mtx_dir);
    Some(out)
}

/// Normalizes a filesystem path into a deterministic lock-table key (`hex`-encoded relative/canonical path).
///
/// # Arguments
///
/// * `path` - Target data or write-gate path.
#[must_use]
pub fn normalize_wasm_lock_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.strip_prefix("./").unwrap_or(&raw);
    hex_encode_rpc_bytes(trimmed.as_bytes())
}

/// Acquires a cross-process / multi-connector advisory file lock (`"FLOCK"`) inside `lock_root`,
/// returning `Some(token)` on grant or `None` on sharing contention.
///
/// # Arguments
///
/// * `lock_root` - Shared `.coblang_locks` directory.
/// * `key` - Normalized lock target key (`primary` or `wgate:...`).
/// * `exclusive` - `true` for exclusive (`LOCK_EX`), `false` for shared (`LOCK_SH`).
#[must_use]
pub fn acquire_wasm_fs_flock_in(lock_root: &Path, key: &str, exclusive: bool) -> Option<u64> {
    let pid = active_wasm_guest_pid();
    let tok = WASM_FLOCK_TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    with_wasm_fs_lock_table(lock_root, |rows| {
        let conflict = rows
            .iter()
            .any(|(kind, k, _, _, ex)| kind == "F" && k == key && (exclusive || *ex));
        if conflict {
            None
        } else {
            rows.push((String::from("F"), String::from(key), pid, tok, exclusive));
            Some(tok)
        }
    })
    .flatten()
}

/// Releases a previously granted advisory file lock `token` from `lock_root`.
///
/// # Arguments
///
/// * `lock_root` - Shared `.coblang_locks` directory.
/// * `token` - Lock token returned by [`acquire_wasm_fs_flock_in`].
pub fn release_wasm_fs_flock_in(lock_root: &Path, token: u64) {
    if token == 0 {
        return;
    }
    let _ignored = with_wasm_fs_lock_table(lock_root, |rows| {
        rows.retain(|(kind, _, _, tok, _)| !(kind == "F" && *tok == token));
    });
}

/// Acquires a non-blocking cross-process record byte-slot lock (`"R"`) inside `lock_root`.
///
/// # Arguments
///
/// * `lock_root` - Shared `.coblang_locks` directory.
/// * `path` - Target COBOL data file path.
/// * `slot_offset` - Byte-range record lock slot offset.
/// * `exclusive` - `true` for exclusive record lock, `false` for shared.
#[must_use]
pub fn try_acquire_wasm_fs_record_lock_in(
    lock_root: &Path,
    path: &Path,
    slot_offset: u64,
    exclusive: bool,
) -> bool {
    let pid = active_wasm_guest_pid();
    let key = format!("{}:{slot_offset}", normalize_wasm_lock_key(path));
    with_wasm_fs_lock_table(lock_root, |rows| {
        let conflict = rows.iter().any(|(kind, k, owner_pid, _, ex)| {
            kind == "R" && k == &key && *owner_pid != pid && (exclusive || *ex)
        });
        if conflict {
            return false;
        }
        if !rows.iter().any(|(kind, k, owner_pid, _, ex)| {
            kind == "R" && k == &key && *owner_pid == pid && *ex >= exclusive
        }) {
            rows.retain(|(kind, k, owner_pid, _, _)| {
                !(kind == "R" && k == &key && *owner_pid == pid)
            });
            rows.push((String::from("R"), key, pid, slot_offset, exclusive));
        }
        true
    })
    .unwrap_or(true)
}

/// Releases a cross-process record byte-slot lock (`"R"`) owned by the active virtual PID from `lock_root`.
///
/// # Arguments
///
/// * `lock_root` - Shared `.coblang_locks` directory.
/// * `path` - Target COBOL data file path.
/// * `slot_offset` - Byte-range record lock slot offset.
pub fn release_wasm_fs_record_lock_in(lock_root: &Path, path: &Path, slot_offset: u64) {
    let pid = active_wasm_guest_pid();
    let key = format!("{}:{slot_offset}", normalize_wasm_lock_key(path));
    let _ignored = with_wasm_fs_lock_table(lock_root, |rows| {
        rows.retain(|(kind, k, owner_pid, _, _)| !(kind == "R" && k == &key && *owner_pid == pid));
    });
}

/// Purges all file and record locks owned by the current WebAssembly virtual PID on run-unit exit.
///
/// # Arguments
///
/// * `lock_root` - Shared `.coblang_locks` directory.
pub fn purge_current_pid_wasm_fs_locks_in(lock_root: &Path) {
    if !crate::rt_pal::rt_fs_is_dir(lock_root) {
        return;
    }
    let pid = active_wasm_guest_pid();
    let _ignored = with_wasm_fs_lock_table(lock_root, |rows| {
        rows.retain(|(_, _, owner_pid, _, _)| *owner_pid != pid);
    });
}
