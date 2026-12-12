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
        let _ = buf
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
#[expect(
    unsafe_code,
    reason = "Audited UTF-8 path extraction for `coblang_rt_vfs_*` C-ABI exports."
)]
unsafe fn decode_vfs_path<'a>(path_ptr: *const u8, path_len: u64) -> Option<&'a Path> {
    let len = usize::try_from(path_len).ok()?;
    if len == 0 || path_ptr.is_null() {
        return None;
    }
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

/// Pre-initializes all built-in `CBL_*` / `C$*` subroutines, file-handler hooks, and static TU
/// registrations so build-time WebAssembly snapshotters (`-fwasm-preinit` / `wizer.initialize`)
/// can snapshot linear memory for sub-50-microsecond cold starts.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_wasm_preinit` C-ABI symbol for `wizer.initialize`."
)]
pub extern "C" fn coblang_rt_wasm_preinit() {
    crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
}
